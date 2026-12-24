//! A saved session, as the value the shell replays onto the screen.
//!
//! Upstream replays a resumed session's turns into the transcript through the
//! adapters a live turn goes through (`hydrateResumedSession` and
//! `replayHistoryToSinkIncremental`, `vercel-labs/fx@c1db9191
//! src/core/app/app_session_runtime.zig:2368-2470`, `:4753-4810`): the resume
//! notice first, then for every turn the user's card, what the assistant did,
//! and the turn's summary. This module is the half of that which reads the log:
//! a [`Hydration`] is built from a [`DurableState`] on the side that holds the
//! session -- the runtime thread, or the launch before the terminal is taken --
//! and handed across as plain text, so the thread that holds the terminal never
//! reads a file for it. What the shell writes from it is `super::shell`'s
//! `Shell::hydrate`, through the same card, presenter, tool group and summary a
//! live turn's events reach.
//!
//! The steps keep the log's order, which is upstream's: each tool step's text,
//! then its calls and their results (`writeExecutionHistoryToSink`, `:4875-4920`,
//! run at `:4769` and `:4789`), then the turn's closing answer (`:4773-4775`,
//! `:4793-4795`) -- the text of the step that asked for no tool, which is the
//! log's last step. A step none of whose calls came back is not replayed, text
//! and all, and a call that never came back has no row: upstream's history
//! keeps only the calls with a result, and only the steps with one
//! (`buildNormalExecutionMemory`, `execution_memory.zig:449-452`,
//! `dupeCompletedPersistedToolCalls`). A call the turn's stop cancelled has one
//! that says so, and its row is replayed as fx v0.0.21's is
//! (`fx-resume-tools-40x120-resumed`).

use std::collections::HashMap;

use crate::agent::TurnError;
use crate::session::{
    CallEnd, DurableState, HistoryTurn, LineCounts, ModelCall, SteerSource, TerminalReason,
    ToolEnding, TurnStep,
};
use crate::tools::question::{decode_answers, SavedAnswer, ASK_USER_QUESTION};
use crate::tools::row::{reason, End};
use crate::tools::{terminal, LineChanges, Outcome, Registry, Shown};

/// A resumed session, ready to be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hydration {
    /// What the session is called ([`DurableState::title`]): the resume
    /// notice's body and the window's title. `None` for one with no title.
    pub(crate) title: Option<String>,
    pub(crate) turns: Vec<HydratedTurn>,
    /// The model the runtime continues the session in, for the hint row. `None`
    /// where the caller already shows the right one -- the launch, whose band
    /// is built from the configuration the session's model was restored into.
    pub(crate) model: Option<String>,
    /// The effort and speed switches the runtime continues the session in --
    /// the ones the session recorded, which a resume puts back as upstream's
    /// does (`restoreRuntimePreferences`) -- for the hint row and for what
    /// `/fast` and the picker start from. `None` where the caller already
    /// holds them, as for [`Self::model`].
    pub(crate) settings: Option<crate::provider::effort::TurnSettings>,
    /// Whether the Fast mode those settings carry stays **bound** to the
    /// model (the footer's `⚡︎`): only when the session recorded the selection
    /// the session was configured with -- the same provider, the same model
    /// and the same Fast (`restoredFastModeModelBound`,
    /// `app_session_runtime.zig:6318-6328`;
    /// [`super::worker::Resumption::keeps_fast_binding`]). Read only beside
    /// [`Self::settings`].
    pub(crate) keeps_fast_binding: bool,
    /// The provider the runtime continues the session on, and whether it has
    /// nothing to authenticate with, when the resume moved it there -- to the
    /// provider the session recorded, as upstream's resume puts it back
    /// (`restoreRuntimePreferences`, `app_session_runtime.zig:6147`) -- for
    /// the hint row, `/provider`'s ` · current` and the catalog the band
    /// holds. `None` when it did not move, and for the launch, whose band is
    /// built from the configuration the provider was restored into.
    pub(crate) provider: Option<(crate::provider::ProviderId, bool)>,
    /// The provider the session continues on, when it has nothing to
    /// authenticate with: said once, under the replay, as upstream's resume
    /// says it (`restoreSessionCredential`'s `.missing`,
    /// `app_auth_runtime.zig:151-180`; [`super::worker::unauthenticated`]).
    pub(crate) unauthenticated: Option<crate::provider::ProviderId>,
    /// Whether the session's recorded model was one xfx would not have
    /// written, so it continues on the model in force instead
    /// ([`super::worker::Resumption::replaces_model`]): said once, under the
    /// replay, quoting neither.
    pub(crate) model_replaced: bool,
    /// Whether older turns stay in the log, unread: said above the first one
    /// shown ([`crate::session::store::TOO_LARGE_TO_LOAD`]).
    pub(crate) cut: bool,
    /// What the context meter shows until the next turn is counted
    /// ([`DurableState::context_used`]).
    pub(crate) context_used: Option<u64>,
    /// That the session worked in another folder until now, said once under
    /// the replay ([`crate::session::Moved::sentence`]).
    pub(crate) moved: Option<String>,
    /// The number the next attached image takes: one past the highest the
    /// session's prompts already name, so `[Image #N]` never means two images
    /// in one conversation (upstream rebases a resumed session's ids the same
    /// way, `vision-route-fake-gateway.test.ts:1871`).
    pub(crate) next_image: u32,
}

/// One turn of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HydratedTurn {
    /// The prompt exactly as the log holds it -- what the model was sent, what
    /// the turn's summary counts, and what its card is made from: each
    /// `[Image #N]` that names one of [`Self::images`] is a badge there, as a
    /// live card's is (`super::shell`'s `card_line`).
    pub(crate) sent: String,
    pub(crate) steps: Vec<HydratedStep>,
    pub(crate) ending: Ending,
    /// When it started and when it concluded, as the log has them
    /// ([`crate::session::TurnTiming`]): the times its entries in the full
    /// transcript carry.
    pub(crate) started_at_ms: i64,
    pub(crate) concluded_at_ms: Option<i64>,
    /// What the full transcript shows of each call that the screen does not:
    /// its arguments, its whole result and when that came
    /// ([`super::full_transcript::details_of`]).
    pub(crate) details: Vec<(String, super::full_transcript::Detail)>,
    /// Each image the prompt sent, by its number and the file the log says it
    /// was read from: what the card's badge links to, as a live card's does
    /// (`expandPlaceholdersWithLinkedBadges`, `user_message_card.zig:222-230`).
    /// The path is not made inert with the text: it reaches the screen only
    /// percent-encoded, through [`super::hyperlink::file_uri`].
    pub(crate) images: Vec<(u32, std::path::PathBuf)>,
}

/// One thing a turn did, in the order it did it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HydratedStep {
    /// Answer text, raw markdown, for the presenter.
    Text(String),
    /// A call, named as a live turn named it before it ran.
    ToolStart { id: String, shown: Shown },
    /// What came back, as the live row said it: the outcome and the lines a
    /// change made, as the log recorded them ([`ToolEnding`], [`LineCounts`]).
    /// A log written before they were recorded settles every call as done or
    /// failed.
    ///
    /// With the reason the live row gave, made from the result the log kept
    /// ([`crate::tools::row::reason`]).
    ToolResult {
        id: String,
        ok: bool,
        outcome: Outcome,
        changes: Option<LineChanges>,
        end: End,
    },
    /// An `ask_user_question` call that came back with an answered batch: its
    /// saved document decoded ([`crate::tools::question::decode_answers`]),
    /// in place of its result, whose row a question never has. Upstream's
    /// replay writes the batch's resolutions from the document
    /// (`writeAnsweredQuestionResult`, `app_session_runtime.zig:4589-4607@481104fd`),
    /// the rows the panel left when it was answered.
    Answered {
        id: String,
        answers: Vec<SavedAnswer>,
    },
    /// One that came back with anything else -- a refusal, a declined batch,
    /// a document that does not decode -- which upstream's replay sends down
    /// its generic path (`:4210-4335`) to the completed row `● Asked`
    /// (capture `fx-p5-question-resume-40x120-resumed`).
    Asked { id: String },
    /// A request to the model, where a live turn made it: the one that wrote
    /// a step's text under that text, and those that failed before it above.
    Called(Box<ModelCall>),
    /// What the user said at an approval, as the live amendment row says it.
    Feedback(String),
    /// A prompt the person sent into the turn, as its card was written when
    /// the turn took it.
    Steer(String),
}

/// How a turn ended, as far as its summary row is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ending {
    /// It concluded: the summary row, from how long it took and the out its
    /// live summary said, as the log kept it
    /// ([`crate::session::TurnTiming::output_tokens`]). `None` where the log
    /// kept no count at all, and the replay estimates the text it has instead.
    Concluded { seconds: u64, output: Option<u64> },
    /// The user stopped it: upstream's turn cancellation line
    /// (`appendTurnCancellation`, `app_session_runtime.zig:3994-4005`, written
    /// at `:4796-4800`).
    Cancelled,
    /// The user stopped the automatic compaction it began with: upstream
    /// writes nothing after the card, its cancellation line being only for a
    /// stop whose origin is the turn (`:4796-4800`, `cancellation_origin`;
    /// e2e `tui-compaction-activity.test.ts:481-488`).
    CompactionCancelled,
    /// It failed: upstream's `✗ system: failed` (`interruptedTurnNotice`,
    /// `session.zig:45-50`, written at `:4801-4803`), whatever the live turn's
    /// sentence was.
    Failed,
    /// Its process left it: it wrote no conclusion of its own.
    Unconcluded,
    /// The same at a question, which is asked again under it: the turn goes
    /// on, so nothing ends it (`interruptedTurnEnd`'s `.none`,
    /// `app_session_runtime.zig`, `vercel-labs/fx` v0.0.21).
    GoesOn,
}

impl Hydration {
    /// What `state` replays as.
    pub(crate) fn of(state: &DurableState, model: Option<String>) -> Self {
        let mut turns: Vec<_> = state.loaded_turns().iter().map(turn).collect();
        if let Some(last) = turns.last_mut().filter(|_| state.stopped_question()) {
            last.ending = Ending::GoesOn;
        }
        Self {
            title: state.title(),
            turns,
            cut: state.in_log > 0,
            model,
            settings: None,
            keeps_fast_binding: true,
            provider: None,
            unauthenticated: None,
            model_replaced: false,
            moved: None,
            context_used: state.context_used,
            next_image: state
                .turns
                .iter()
                .flat_map(|turn| turn.images.iter())
                .map(|image| image.recorded.id.saturating_add(1))
                .max()
                .unwrap_or(1),
        }
    }
}

fn turn(turn: &HistoryTurn) -> HydratedTurn {
    let registry = Registry::builtin();
    // The calls that came back, and with what: one the turn's stop ended too,
    // whose row says that it was stopped. Not a question, which has no row to
    // say it: the turn's own line does.
    let answered: HashMap<&str, &str> = turn
        .steps
        .iter()
        .filter_map(|step| match step {
            TurnStep::ToolResult {
                call_id,
                tool,
                output,
                ending,
                ..
            } if *ending != Some(ToolEnding::Cancelled) || *tool != ASK_USER_QUESTION.name() => {
                Some((call_id.as_str(), output.as_str()))
            }
            _ => None,
        })
        .collect();
    // What each was shown as, which its reason is made with.
    let mut shown_as: HashMap<&str, Shown> = HashMap::new();
    let mut steps = Vec::new();
    // The starts of a step that asked a question, each held until its own
    // result. Upstream's replay writes each call of a step and then its
    // result, call by call (`writeExecutionHistoryToSink`,
    // `app_session_runtime.zig:4120-4127@481104fd`), and an ask's row is
    // never one of a group's: it ends the run of calls before it
    // (`statusNamesAsk`, `tool_group_projection.zig:1356-1359`, `:1372`).
    // So `read`, `ask`, `read` replays as a group of one, the ask's row and
    // another group of one, each read settled in its own; a start written
    // ahead of the ask would leave its call running in the group the ask
    // closed. A step with no question writes its starts together, as before:
    // a group drawn whole is the same group.
    let mut held: Vec<HydratedStep> = Vec::new();
    for (index, step) in turn.steps.iter().enumerate() {
        let (before, after) = calls_at(turn, index);
        steps.extend(before);
        match step {
            TurnStep::Assistant {
                text, tool_calls, ..
            } => {
                steps.append(&mut held);
                let came_back: Vec<_> = tool_calls
                    .iter()
                    .filter(|call| answered.contains_key(call.id.as_str()))
                    .collect();
                if !tool_calls.is_empty() && came_back.is_empty() {
                    steps.extend(after);
                    continue;
                }
                let text = turn.shown(text);
                if !text.is_empty() {
                    steps.push(HydratedStep::Text(text.to_string()));
                }
                steps.extend(after);
                let asks = came_back
                    .iter()
                    .any(|call| call.name == ASK_USER_QUESTION.name());
                // A call to a tool this build does not offer never started on
                // a live screen either: the turn ended on it before any row
                // (`agent::machine`'s `ToolCallUnsupported`). A question
                // never starts a row at all (`super::toolgroup`'s `start`).
                let starts: Vec<HydratedStep> = came_back
                    .into_iter()
                    .filter(|call| call.name != ASK_USER_QUESTION.name())
                    .filter_map(|call| {
                        let output = answered.get(call.id.as_str()).copied().unwrap_or("");
                        let shown = match registry.spec(&call.name) {
                            // A call about a running command was shown by
                            // that command's name, which only its result has.
                            Some(spec) => match terminal::asked_about(spec, &call.input) {
                                Some(id) => spec.shown(&call.input).of_command(
                                    terminal::command_in(output)
                                        .unwrap_or_else(|| terminal::unnamed(&id)),
                                ),
                                None => spec.shown(&call.input),
                            },
                            None if call.name.starts_with("mcp_") => {
                                crate::tools::mcp::shown_with(&call.name, output)
                            }
                            None => return None,
                        };
                        shown_as.insert(&call.id, shown.clone());
                        Some(HydratedStep::ToolStart {
                            id: call.id.clone(),
                            shown,
                        })
                    })
                    .collect();
                if asks {
                    held.extend(starts);
                } else {
                    steps.extend(starts);
                }
            }
            TurnStep::ToolResult {
                call_id,
                tool,
                ok,
                output,
                ending,
                lines,
                ..
            } => {
                // The turn's own line says that a question was cut off.
                if !answered.contains_key(call_id.as_str()) {
                    continue;
                }
                if let Some(at) = held.iter().position(
                    |start| matches!(start, HydratedStep::ToolStart { id, .. } if id == call_id),
                ) {
                    steps.push(held.remove(at));
                }
                // Told apart by the result's own tool name, as upstream's
                // replay tells it (`result.tool_name`, `:4596`). Only a
                // successful call's document is read: a failed one with a
                // document in it is not an answered batch (`:4595`; the
                // `failed` case of upstream's `execution replay keeps
                // invalid question results on the generic path`,
                // `:7991-8035`). Every other ending is the grey `● Asked`.
                // For a failed call that is xfx's own mapping, not
                // upstream's: upstream draws a failed call with its red
                // marker (`lifecycleMarker`'s `.failed`,
                // `transcript/runtime.zig:616@481104fd`). But xfx's failed
                // asks are its refusals, which xfx records as failed calls
                // where upstream's are a successful call's text
                // (`docs/parity.md`'s adaptation (7)), so the screen shows
                // what upstream's shows for the same refusal.
                if tool == ASK_USER_QUESTION.name() {
                    let id = call_id.clone();
                    steps.push(match ok.then(|| decode_answers(output)).flatten() {
                        Some(answers) => HydratedStep::Answered { id, answers },
                        None => HydratedStep::Asked { id },
                    });
                    continue;
                }
                let outcome = outcome(*ending);
                steps.push(HydratedStep::ToolResult {
                    id: call_id.clone(),
                    ok: *ok,
                    outcome,
                    changes: lines.map(changes),
                    end: End {
                        reason: shown_as
                            .get(call_id.as_str())
                            .and_then(|shown| reason(shown, *ok, outcome, output)),
                        file: None,
                    },
                });
            }
            TurnStep::ToolFeedback { text, .. } => {
                steps.push(HydratedStep::Feedback(text.clone()));
            }
            TurnStep::Steered { text, source } => steps.push(match source {
                SteerSource::User => HydratedStep::Steer(text.clone()),
                // xfx's words, which no live screen showed: only the break
                // between the two answers was.
                SteerSource::Goal => HydratedStep::Text(crate::goal::BETWEEN_ANSWERS.to_string()),
            }),
        }
    }
    // A start whose result the log does not hold where it should: written as
    // a step without a question writes it, rather than dropped.
    steps.append(&mut held);
    let (before, after) = calls_at(turn, turn.steps.len());
    steps.extend(before.chain(after));
    let ending = match &turn.outcome {
        Some(outcome) if outcome.is_left() => Ending::Unconcluded,
        Some(crate::session::TurnConclusion::Final { .. }) => {
            let timing = turn.timing;
            let elapsed = timing
                .concluded_at_ms
                .map_or(0, |end| end.saturating_sub(timing.started_at_ms))
                .saturating_sub(timing.compacted_ms)
                .max(0);
            Ending::Concluded {
                seconds: u64::try_from(elapsed / 1_000).unwrap_or(0),
                output: timing.output_tokens,
            }
        }
        // A stop the automatic compaction took says so in its own field,
        // whatever its sentence (`app_session_runtime.zig:4796-4800`).
        Some(crate::session::TurnConclusion::Interrupted {
            cancellation_origin: crate::session::CancellationOrigin::Compaction,
            ..
        }) => Ending::CompactionCancelled,
        // How it ended, as the log says: upstream's line is chosen by this
        // and nothing else (`terminal_reason`, `app_session_runtime.zig:
        // 4796-4803`).
        Some(crate::session::TurnConclusion::Interrupted {
            terminal_reason: Some(TerminalReason::Cancelled),
            ..
        }) => Ending::Cancelled,
        Some(crate::session::TurnConclusion::Interrupted {
            terminal_reason: Some(TerminalReason::Failed),
            ..
        }) => Ending::Failed,
        // A log from before the field: the sentence the live turn ended on,
        // and a stop's is always this one ([`TurnError::Cancelled`]).
        Some(crate::session::TurnConclusion::Interrupted {
            reason,
            terminal_reason: None,
            ..
        }) if *reason == TurnError::Cancelled.to_string() => Ending::Cancelled,
        Some(crate::session::TurnConclusion::Interrupted { .. }) => Ending::Failed,
        None => Ending::Unconcluded,
    };
    HydratedTurn {
        sent: turn.user.clone(),
        steps,
        ending,
        started_at_ms: turn.timing.started_at_ms,
        concluded_at_ms: turn.timing.concluded_at_ms,
        details: super::full_transcript::details_of(&turn.steps, &turn.seqs.steps_at_ms),
        images: turn
            .images
            .iter()
            .map(|image| {
                (
                    image.recorded.id,
                    std::path::PathBuf::from(&image.recorded.path),
                )
            })
            .collect(),
    }
}

/// The requests made ahead of the turn's step `step`, split at the text of that
/// step (`stepModelCalls`, `full_transcript_metadata.zig`, `vercel-labs/fx`
/// v0.0.21): under it the last one that showed text -- an attempt's text gives
/// way only to a later one's -- and what came after that. With none that did,
/// the last, unless it failed and so wrote nothing. Ahead of a step that is not
/// an answer they all come before it.
fn calls_at(
    turn: &HistoryTurn,
    step: usize,
) -> (
    impl Iterator<Item = HydratedStep>,
    impl Iterator<Item = HydratedStep>,
) {
    let own: Vec<&ModelCall> = turn
        .seqs
        .calls
        .iter()
        .filter(|(before, _)| *before == step)
        .map(|(_, call)| call)
        .collect();
    let wrote = own.iter().rposition(|call| call.showed_text).or_else(|| {
        let failed = |call: &&ModelCall| matches!(call.end, CallEnd::Failed { .. });
        let last = own.last().filter(|call| !failed(call))?;
        (!last.notes).then(|| own.len() - 1)
    });
    let answers = matches!(turn.steps.get(step), Some(TurnStep::Assistant { .. }));
    let split = wrote.filter(|_| answers).unwrap_or(own.len());
    let step = |call: &&ModelCall| HydratedStep::Called(Box::new((*call).clone()));
    let (before, after) = own.split_at(split);
    let (before, after): (Vec<_>, Vec<_>) = (
        before.iter().map(step).collect(),
        after.iter().map(step).collect(),
    );
    (before.into_iter(), after.into_iter())
}

/// The row's outcome, from what the log recorded of it.
fn outcome(ending: Option<ToolEnding>) -> Outcome {
    match ending {
        None | Some(ToolEnding::Other) => Outcome::Finished,
        Some(ToolEnding::Unchanged) => Outcome::Unchanged,
        Some(ToolEnding::Denied) => Outcome::Denied,
        Some(ToolEnding::Exited { code }) => Outcome::Exited(code),
        Some(ToolEnding::Signalled { signal }) => Outcome::Signalled(signal),
        Some(ToolEnding::Running) => Outcome::Running,
        Some(ToolEnding::TimedOut) => Outcome::TimedOut,
        Some(ToolEnding::Cancelled) => Outcome::Cancelled,
    }
}

fn changes(lines: LineCounts) -> LineChanges {
    LineChanges {
        added: usize::try_from(lines.added).unwrap_or(usize::MAX),
        removed: usize::try_from(lines.removed).unwrap_or(usize::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::session::{RecordedToolCall, TerminalReason, TurnConclusion, TurnTiming};
    use serde_json::json;

    fn concluded(user: &str, steps: Vec<TurnStep>, timing: TurnTiming) -> HistoryTurn {
        HistoryTurn {
            user: user.to_string(),
            images: Vec::new(),
            goal: false,
            steps,
            outcome: Some(TurnConclusion::Final {
                finish_reason: "stop".to_string(),
                steps: 1,
            }),
            timing,
            seqs: crate::session::TurnSeqs::default(),
        }
    }

    #[test]
    fn a_replayed_card_shows_the_badges_and_the_summary_counts_what_was_sent() {
        // `fx-image-40x120-resumed`: the replayed card is `┃ [Image 3][Image 4]
        // what is in this image?` and its summary `↑12`, the count of the
        // prompt the model was sent.
        let image = |id: u32| crate::session::TurnImage {
            recorded: crate::session::RecordedImage {
                id,
                path: "/w/shot.png".to_string(),
                media_type: "image/png".to_string(),
                sha256: "0".repeat(64),
                bytes: 73,
            },
            snapshot: crate::session::Snapshot::Unread,
        };
        let mut turn = concluded(
            "[Image #3][Image #4] what is in this image? [Image #9]",
            Vec::new(),
            TurnTiming::default(),
        );
        turn.images = vec![image(3), image(4)];
        let state = DurableState {
            id: "s".to_string(),
            created_at_ms: 0,
            updated_at_ms: 0,
            origin_workspace_root: "/w".to_string(),
            workspace_root: "/w".to_string(),
            model: "m".to_string(),
            provider: None,
            permission_mode: crate::config::PermissionMode::Auto,
            turns: vec![turn],
            in_log: 0,
            grants: Vec::new(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            context_sources: Vec::new(),
            last_event_seq: 0,
            renamed: None,
            goal: None,
            turn_settings: None,
            checkpoint: None,
            context_used: None,
            calibration: None,
        };
        let replay = Hydration::of(&state, None);
        // The card is made from the prompt as sent and the turn's images; `#9`
        // names no image of the turn, so it stays the user's own words there
        // (`super::shell`'s cases).
        assert_eq!(
            replay.turns[0]
                .images
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            [3, 4]
        );
        assert_eq!(
            replay.turns[0].sent,
            "[Image #3][Image #4] what is in this image? [Image #9]"
        );
        assert_eq!(replay.next_image, 5);
    }

    #[test]
    fn a_turn_replays_its_steps_in_the_order_the_log_holds_them() {
        let turn = concluded(
            "read it",
            vec![
                TurnStep::Assistant {
                    text: "Looking.".to_string(),
                    tool_calls: vec![
                        RecordedToolCall {
                            id: "c1".to_string(),
                            name: "read_file".to_string(),
                            input: json!({ "path": "a.txt" }),
                        },
                        RecordedToolCall {
                            id: "c2".to_string(),
                            name: "no_such_tool".to_string(),
                            input: json!({}),
                        },
                    ],
                    raw_content: Vec::new(),
                    responses_state: Vec::new(),
                    wire: None,
                    model: None,
                },
                TurnStep::ToolResult {
                    ending: None,
                    lines: None,
                    change: None,
                    call_id: "c1".to_string(),
                    tool: "read_file".to_string(),
                    ok: false,
                    output: "no such path: `a.txt`\nmore".to_string(),
                    images: Vec::new(),
                },
                TurnStep::ToolFeedback {
                    call_id: "c1".to_string(),
                    text: "use b".to_string(),
                },
                TurnStep::Assistant {
                    text: "Done.".to_string(),
                    tool_calls: Vec::new(),
                    raw_content: Vec::new(),
                    responses_state: Vec::new(),
                    wire: None,
                    model: None,
                },
            ],
            TurnTiming {
                started_at_ms: 10_000,
                concluded_at_ms: Some(52_999),
                // `2s`, as its live summary said: the compaction is left out.
                compacted_ms: 40_000,
                output_tokens: Some(40),
            },
        );
        let replayed = super::turn(&turn);
        assert_eq!(replayed.sent, "read it");
        assert_eq!(replayed.steps.len(), 5, "{:?}", replayed.steps);
        assert_eq!(
            replayed.steps[0],
            HydratedStep::Text("Looking.".to_string())
        );
        match &replayed.steps[1] {
            HydratedStep::ToolStart { id, shown } => {
                assert_eq!(id, "c1");
                assert_eq!(shown.target.as_deref(), Some("a.txt"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            replayed.steps[2],
            HydratedStep::ToolResult {
                id: "c1".to_string(),
                ok: false,
                outcome: Outcome::Finished,
                changes: None,
                end: End {
                    reason: Some("no such path: `a.txt`".to_string()),
                    file: None,
                },
            }
        );
        assert_eq!(
            replayed.steps[3],
            HydratedStep::Feedback("use b".to_string())
        );
        assert_eq!(replayed.steps[4], HydratedStep::Text("Done.".to_string()));
        assert_eq!(
            replayed.ending,
            Ending::Concluded {
                seconds: 2,
                output: Some(40)
            }
        );
        // And what the full transcript shows of the calls, with the times its
        // entries carry: every call the log has, the one no row is drawn for
        // included -- its details wait for a row that never comes and go
        // with the turn (`super::super::full_transcript`'s `turn_over`).
        assert_eq!(
            (replayed.started_at_ms, replayed.concluded_at_ms),
            (10_000, Some(52_999))
        );
        let ids: Vec<&str> = replayed.details.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["c1", "c2", "c1"]);
        assert_eq!(
            replayed.details[2].1,
            super::super::full_transcript::Detail::Result(
                "no such path: `a.txt`\nmore".to_string()
            )
        );
    }

    fn call(id: &str, name: &str, input: serde_json::Value) -> RecordedToolCall {
        RecordedToolCall {
            id: id.to_string(),
            name: name.to_string(),
            input,
        }
    }

    fn asked(text: &str, calls: Vec<RecordedToolCall>) -> TurnStep {
        TurnStep::Assistant {
            text: text.to_string(),
            tool_calls: calls,
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        }
    }

    fn came_back(
        id: &str,
        ok: bool,
        ending: Option<ToolEnding>,
        lines: Option<LineCounts>,
    ) -> TurnStep {
        TurnStep::ToolResult {
            images: Vec::new(),
            call_id: id.to_string(),
            tool: "t".to_string(),
            ok,
            output: "out".to_string(),
            ending,
            lines,
            change: None,
        }
    }

    /// What came back for the `ask_user_question` call `id`.
    fn answered_with(id: &str, ok: bool, output: &str, ending: Option<ToolEnding>) -> TurnStep {
        TurnStep::ToolResult {
            images: Vec::new(),
            call_id: id.to_string(),
            tool: "ask_user_question".to_string(),
            ok,
            output: output.to_string(),
            ending,
            lines: None,
            change: None,
        }
    }

    /// Each step named: `start`/`result` with the call, `answered` with the
    /// batch's size, `asked`, or the text.
    fn named(turn: &HydratedTurn) -> Vec<String> {
        turn.steps
            .iter()
            .map(|step| match step {
                HydratedStep::Text(text) => text.clone(),
                HydratedStep::ToolStart { id, .. } => format!("start {id}"),
                HydratedStep::ToolResult { id, .. } => format!("result {id}"),
                HydratedStep::Answered { answers, .. } => format!("answered {}", answers.len()),
                HydratedStep::Asked { .. } => "asked".to_string(),
                HydratedStep::Called(call) => format!("called {}", call.model),
                HydratedStep::Feedback(text) | HydratedStep::Steer(text) => text.clone(),
            })
            .collect()
    }

    #[test]
    fn an_ask_replays_its_decoded_batch_or_one_asked_row_and_never_a_tool_row() {
        // `writeAnsweredQuestionResult` (`app_session_runtime.zig:
        // 4589-4607@481104fd`): a successful call whose document decodes is its
        // batch; anything else takes the generic path (`:4210-4335`) to
        // `● Asked`. No start and no result of the tool group's for either: a
        // question is never one of a group's rows.
        let document = r#"[{"question":"Q 1?","answer":"A 1"},{"question":"Q 2?","answer":"B"}]"#;
        for (ok, output, want) in [
            (true, document, "answered 2"),
            (false, document, "asked"),
            (true, "(user cancelled the question)", "asked"),
            (
                false,
                "(ask_user_question: provide 1 to 20 questions)",
                "asked",
            ),
            (true, r#"[{"question":"Q"}]"#, "asked"),
            (true, r#"[["Q 1?","A 1"]]"#, "asked"),
            (
                true,
                r#"[{"question":"Q 1?","answer":"A 1"},["Q 2?","B"]]"#,
                "asked",
            ),
        ] {
            let turn = concluded(
                "q",
                vec![
                    asked("", vec![call("q", "ask_user_question", json!({}))]),
                    answered_with("q", ok, output, None),
                    asked("Done.", Vec::new()),
                ],
                TurnTiming::default(),
            );
            assert_eq!(named(&super::turn(&turn)), [want, "Done."], "{ok} {output}");
        }
        let turn = concluded(
            "q",
            vec![
                asked("", vec![call("q", "ask_user_question", json!({}))]),
                answered_with("q", true, document, None),
            ],
            TurnTiming::default(),
        );
        let HydratedStep::Answered { answers, .. } = &super::turn(&turn).steps[0] else {
            panic!("not answered");
        };
        assert_eq!(answers[1].question, "Q 2?");
        assert_eq!(answers[1].answer, "B");
        // A batch the stop cut off has no result to replay, as upstream's
        // history keeps none (`buildNormalExecutionMemory`), and its step
        // nothing either.
        let turn = concluded(
            "q",
            vec![
                asked("", vec![call("q", "ask_user_question", json!({}))]),
                answered_with("q", false, "aborted by user", Some(ToolEnding::Cancelled)),
            ],
            TurnTiming::default(),
        );
        assert_eq!(named(&super::turn(&turn)), Vec::<String>::new());
    }

    #[test]
    fn a_step_that_asked_starts_each_of_its_calls_just_before_its_result() {
        // `writeExecutionHistoryToSink`, `app_session_runtime.zig:
        // 4120-4127@481104fd`: call, then its result, call by call -- so the
        // ask's row ends the group of the read before it, and the read after
        // it starts a group of its own, settled in it.
        let turn = concluded(
            "q",
            vec![
                asked(
                    "Looking.",
                    vec![
                        call("r1", "read_file", json!({ "path": "a.txt" })),
                        call("q", "ask_user_question", json!({})),
                        call("r2", "read_file", json!({ "path": "b.txt" })),
                    ],
                ),
                came_back("r1", false, None, None),
                answered_with(
                    "q",
                    false,
                    "(ask_user_question: provide 1 to 20 questions)",
                    None,
                ),
                came_back("r2", false, None, None),
                asked("Done.", Vec::new()),
            ],
            TurnTiming::default(),
        );
        assert_eq!(
            named(&super::turn(&turn)),
            [
                "Looking.",
                "start r1",
                "result r1",
                "asked",
                "start r2",
                "result r2",
                "Done."
            ]
        );
        // The ask last: both reads start and settle before it, so they are
        // one group of two and the ask's row follows it.
        let turn = concluded(
            "q",
            vec![
                asked(
                    "",
                    vec![
                        call("r1", "read_file", json!({ "path": "a.txt" })),
                        call("r2", "read_file", json!({ "path": "b.txt" })),
                        call("q", "ask_user_question", json!({})),
                    ],
                ),
                came_back("r1", false, None, None),
                came_back("r2", false, None, None),
                answered_with(
                    "q",
                    false,
                    "(ask_user_question: provide 1 to 20 questions)",
                    None,
                ),
            ],
            TurnTiming::default(),
        );
        assert_eq!(
            named(&super::turn(&turn)),
            ["start r1", "result r1", "start r2", "result r2", "asked"]
        );
        // The ask first: its row, then the read's start and its result.
        let turn = concluded(
            "q",
            vec![
                asked(
                    "",
                    vec![
                        call("q", "ask_user_question", json!({})),
                        call("r1", "read_file", json!({ "path": "a.txt" })),
                    ],
                ),
                answered_with(
                    "q",
                    false,
                    "(ask_user_question: provide 1 to 20 questions)",
                    None,
                ),
                came_back("r1", false, None, None),
            ],
            TurnTiming::default(),
        );
        assert_eq!(
            named(&super::turn(&turn)),
            ["asked", "start r1", "result r1"]
        );
        // A step that asked nothing starts its calls together, as before.
        let turn = concluded(
            "q",
            vec![
                asked(
                    "",
                    vec![
                        call("r1", "read_file", json!({ "path": "a.txt" })),
                        call("r2", "read_file", json!({ "path": "b.txt" })),
                    ],
                ),
                came_back("r1", true, None, None),
                came_back("r2", true, None, None),
            ],
            TurnTiming::default(),
        );
        assert_eq!(
            named(&super::turn(&turn)),
            ["start r1", "start r2", "result r1", "result r2"]
        );
        // A held start whose result the log holds out of place -- here
        // before its call -- is still written, at the end, rather than lost.
        let turn = concluded(
            "q",
            vec![
                came_back("r1", true, None, None),
                asked(
                    "",
                    vec![
                        call("q", "ask_user_question", json!({})),
                        call("r1", "read_file", json!({ "path": "a.txt" })),
                    ],
                ),
                answered_with("q", true, "x", None),
            ],
            TurnTiming::default(),
        );
        assert_eq!(
            named(&super::turn(&turn)),
            ["result r1", "asked", "start r1"]
        );
    }

    #[test]
    fn a_call_about_a_running_command_replays_under_the_commands_name() {
        let framed = |status: &str| {
            format!(
                "<command>npm test &amp;&amp; echo ok</command>\n<cwd>.</cwd>\n{status}\
                 <stdout>\n</stdout>\n<stderr>\n</stderr>\n"
            )
        };
        let running = framed("<session_id>cmd-1</session_id>\n<running_ms>9</running_ms>\n");
        let ended = framed("<exit_code>0</exit_code>\n");
        let came_back = |id: &str, ok: bool, output: &str, ending| TurnStep::ToolResult {
            images: Vec::new(),
            call_id: id.to_string(),
            tool: "terminal".to_string(),
            ok,
            output: output.to_string(),
            ending,
            lines: None,
            change: None,
        };
        let turn = concluded(
            "test it",
            vec![
                asked(
                    "",
                    vec![
                        call(
                            "e",
                            "terminal",
                            json!({ "action": "exec", "command": "npm test && echo ok" }),
                        ),
                        call(
                            "w",
                            "terminal",
                            json!({ "action": "wait", "session_id": "cmd-1" }),
                        ),
                        call(
                            "x",
                            "terminal",
                            json!({ "action": "stop", "session_id": "cmd-2" }),
                        ),
                    ],
                ),
                came_back("e", true, &running, Some(ToolEnding::Running)),
                came_back("w", true, &ended, Some(ToolEnding::Exited { code: 0 })),
                came_back("x", false, "terminal knows no running command", None),
            ],
            TurnTiming::default(),
        );
        let steps = super::turn(&turn).steps;
        let rows: Vec<(&str, Option<&str>)> = steps
            .iter()
            .filter_map(|step| match step {
                HydratedStep::ToolStart { shown, .. } => {
                    Some((shown.presentation.done, shown.target.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Ran", Some("npm test && echo ok")),
                ("Observed", Some("npm test && echo ok")),
                ("Stopped", Some("session cmd-2")),
            ]
        );
        assert!(steps.iter().any(|step| matches!(
            step,
            HydratedStep::ToolResult {
                outcome: Outcome::Running,
                ..
            }
        )));
    }

    #[test]
    fn a_result_replays_with_the_outcome_and_the_lines_its_row_had() {
        let turn = concluded(
            "fix it",
            vec![
                asked(
                    "",
                    vec![
                        call("e", "edit_file", json!({ "path": "a.txt" })),
                        call("w", "write_file", json!({ "path": "c.txt" })),
                        call(
                            "x",
                            "terminal",
                            json!({ "action": "exec", "command": "exit 3" }),
                        ),
                        call("n", "edit_file", json!({ "path": "b.txt" })),
                    ],
                ),
                came_back(
                    "e",
                    true,
                    None,
                    Some(LineCounts {
                        added: 1,
                        removed: 1,
                    }),
                ),
                came_back("w", false, Some(ToolEnding::Denied), None),
                came_back("x", true, Some(ToolEnding::Exited { code: 3 }), None),
                came_back("n", true, Some(ToolEnding::Unchanged), None),
            ],
            TurnTiming::default(),
        );
        let results: Vec<(Outcome, Option<LineChanges>)> = super::turn(&turn)
            .steps
            .into_iter()
            .filter_map(|step| match step {
                HydratedStep::ToolResult {
                    outcome, changes, ..
                } => Some((outcome, changes)),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            [
                (
                    Outcome::Finished,
                    Some(LineChanges {
                        added: 1,
                        removed: 1
                    })
                ),
                (Outcome::Denied, None),
                (Outcome::Exited(3), None),
                (Outcome::Unchanged, None),
            ]
        );
    }

    /// Upstream's history keeps only the calls that came back, and only the
    /// steps with one (`execution_memory.zig:449-452`): a call the stop
    /// cancelled has the row that says so, and a step none of whose calls came
    /// back is not replayed.
    #[test]
    fn a_call_the_stop_cancelled_is_replayed_and_a_step_with_nothing_back_is_not() {
        let mut turn = concluded(
            "go",
            vec![
                asked(
                    "First.",
                    vec![
                        call("r", "read_file", json!({ "path": "a.txt" })),
                        call("s", "read_file", json!({ "path": "b.txt" })),
                    ],
                ),
                came_back("r", true, None, None),
                asked(
                    "Then.",
                    vec![call("w", "write_file", json!({ "path": "c.txt" }))],
                ),
                came_back("w", false, Some(ToolEnding::Cancelled), None),
            ],
            TurnTiming::default(),
        );
        turn.outcome = Some(TurnConclusion::Interrupted {
            reason: TurnError::Cancelled.to_string(),
            terminal_reason: None,
            cancellation_origin: crate::session::CancellationOrigin::Turn,
        });
        let replayed = super::turn(&turn);
        let ids: Vec<String> = replayed
            .steps
            .iter()
            .map(|step| match step {
                HydratedStep::Text(text) => text.clone(),
                HydratedStep::ToolStart { id, .. } => format!("start {id}"),
                HydratedStep::ToolResult { id, .. } => format!("result {id}"),
                HydratedStep::Answered { answers, .. } => format!("answered {}", answers.len()),
                HydratedStep::Asked { .. } => "asked".to_string(),
                HydratedStep::Called(call) => format!("called {}", call.model),
                HydratedStep::Feedback(text) | HydratedStep::Steer(text) => text.clone(),
            })
            .collect();
        assert_eq!(
            ids,
            ["First.", "start r", "result r", "Then.", "start w", "result w"]
        );
        assert!(matches!(
            replayed.steps.last(),
            Some(HydratedStep::ToolResult {
                outcome: Outcome::Cancelled,
                ..
            })
        ));
        assert_eq!(replayed.ending, Ending::Cancelled);
    }

    #[test]
    fn a_stop_is_a_cancellation_any_other_interruption_a_failure_and_an_unfinished_turn_nothing() {
        let mut stopped = concluded("q", Vec::new(), TurnTiming::default());
        // The sentence a stop is logged with, pinned: a log written with it
        // must keep replaying as a cancellation.
        assert_eq!(TurnError::Cancelled.to_string(), "the turn was cancelled");
        stopped.outcome = Some(TurnConclusion::Interrupted {
            reason: "the turn was cancelled".to_string(),
            terminal_reason: None,
            cancellation_origin: crate::session::CancellationOrigin::Turn,
        });
        assert_eq!(super::turn(&stopped).ending, Ending::Cancelled);
        stopped.outcome = Some(TurnConclusion::Interrupted {
            reason: "the provider failed: overloaded".to_string(),
            terminal_reason: None,
            cancellation_origin: crate::session::CancellationOrigin::Turn,
        });
        assert_eq!(super::turn(&stopped).ending, Ending::Failed);
        // A stop the automatic compaction took is not the turn's
        // cancellation, and the field says so, not the sentence: with it, any
        // sentence is the compaction's; without it, even the compaction's own
        // sentence is the failure any other would be.
        let compaction = super::super::compaction::Feedback::Cancelled
            .label()
            .to_string();
        for reason in [compaction.clone(), TurnError::Cancelled.to_string()] {
            stopped.outcome = Some(TurnConclusion::Interrupted {
                reason,
                terminal_reason: None,
                cancellation_origin: crate::session::CancellationOrigin::Compaction,
            });
            assert_eq!(super::turn(&stopped).ending, Ending::CompactionCancelled);
        }
        stopped.outcome = Some(TurnConclusion::Interrupted {
            reason: compaction,
            terminal_reason: None,
            cancellation_origin: crate::session::CancellationOrigin::Turn,
        });
        assert_eq!(super::turn(&stopped).ending, Ending::Failed);
        stopped.outcome = None;
        assert_eq!(super::turn(&stopped).ending, Ending::Unconcluded);
    }

    #[test]
    fn a_turn_that_says_how_it_ended_is_read_by_that_and_not_by_its_sentence() {
        // Upstream's replay picks the line by `terminal_reason` alone
        // (`app_session_runtime.zig:4796-4803`): a recorded `cancelled` is the
        // cancellation whatever the sentence, a recorded `failed` the failure
        // even with the stop's sentence; without the field the sentence
        // decides, as it always has.
        let mut turn = concluded("q", Vec::new(), TurnTiming::default());
        let with = |reason: &str, terminal_reason| {
            Some(TurnConclusion::Interrupted {
                reason: reason.to_string(),
                terminal_reason,
                cancellation_origin: crate::session::CancellationOrigin::Turn,
            })
        };
        turn.outcome = with("anything at all", Some(TerminalReason::Cancelled));
        assert_eq!(super::turn(&turn).ending, Ending::Cancelled);
        turn.outcome = with(
            &TurnError::Cancelled.to_string(),
            Some(TerminalReason::Failed),
        );
        assert_eq!(super::turn(&turn).ending, Ending::Failed);
        turn.outcome = with(&TurnError::Cancelled.to_string(), None);
        assert_eq!(super::turn(&turn).ending, Ending::Cancelled);
        turn.outcome = with("the provider failed: overloaded", None);
        assert_eq!(super::turn(&turn).ending, Ending::Failed);
    }
}
