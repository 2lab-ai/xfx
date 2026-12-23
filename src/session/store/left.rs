//! A turn its process left: killed, crashed, or gone with its window while the
//! turn ran, so that no conclusion of it reached the log.
//!
//! The log holds the turn as far as it got -- each call is recorded before it
//! runs, and its result as it comes back -- so what is missing is known by
//! name: the newest step's calls with no result. They run one after another,
//! so the first of them may have been running and the rest had not begun
//! (`answer`, `src/core/continuation/continuation.zig`, `vercel-labs/fx`
//! v0.0.21).
//!
//! A question of the model's is the one call that can be made again, because
//! asking has no effect outside xfx: [`DurableState::stopped_question`] says
//! that a session was left at one, and [`stopped_turn`] is the turn for the
//! machine to go on with once the person has answered.

use super::{
    replay_steps, Checkpoint, DurableState, HistoryTurn, SavedCopy, TurnStep,
    ENDED_BEFORE_COMPLETION, TURN_ABORTED,
};
use crate::gateway::protocol::{Message, Role};
use crate::provider::Wire;
use crate::session::event::RecordedToolCall;
use crate::tools::question::{self, ASK_USER_QUESTION};

/// What the model reads for the call that was running
/// (`unfinished_call_output`).
pub const MAY_HAVE_RUN: &str = "xfx stopped while this tool was running, so it may have partly \
run. Check its effects before running it again.";

/// What it reads for a call of the same step after that one.
pub const NOT_RUN: &str = "xfx stopped before this tool ran.";

/// What it reads for a question with nobody there to ask it again.
pub const NOT_ANSWERED: &str = "xfx stopped before the user answered this question.";

/// What the model reads for `call`, the `at`th of the calls with no result.
pub fn answer(at: usize, call: &str) -> &'static str {
    if call == ASK_USER_QUESTION.name() {
        NOT_ANSWERED
    } else if at == 0 {
        MAY_HAVE_RUN
    } else {
        NOT_RUN
    }
}

/// Closes the messages of a turn its process left: `pending` is the step it
/// was in, each call of which is answered with what is known of it. A turn
/// that was in no step ends as one that was cut off does.
pub(super) fn close(turn: &HistoryTurn, out: &mut Vec<Message>, mut pending: Vec<Message>) {
    let owed = turn.unanswered();
    let answers = owed
        .iter()
        .enumerate()
        .map(|(at, call)| Message::tool_error(call.id.clone(), &call.name, answer(at, &call.name)));
    // Ahead of what the person said beside the step's results, so nothing
    // stands between a call and its answer.
    let after = pending
        .iter()
        .rposition(|message| message.role != Role::User)
        .map_or(pending.len(), |last| last + 1);
    pending.splice(after..after, answers);
    out.append(&mut pending);
    if owed.is_empty() {
        out.push(Message::assistant(
            Some(ENDED_BEFORE_COMPLETION),
            Vec::new(),
        ));
    }
    out.push(Message::user(TURN_ABORTED));
}

impl HistoryTurn {
    /// The calls of the turn's newest step that no result came back for, in
    /// the order they were made.
    pub fn unanswered(&self) -> Vec<&RecordedToolCall> {
        let newest = self
            .steps
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, step)| match step {
                TurnStep::Assistant { tool_calls, .. } if !tool_calls.is_empty() => {
                    Some((at, tool_calls))
                }
                _ => None,
            });
        let Some((at, calls)) = newest else {
            return Vec::new();
        };
        let came_back = |id: &str| {
            self.steps[at..]
                .iter()
                .any(|step| matches!(step, TurnStep::ToolResult { call_id, .. } if call_id == id))
        };
        calls.iter().filter(|call| !came_back(&call.id)).collect()
    }
}

impl DurableState {
    /// Whether the session was left at a question of the model's that can be
    /// put to the person again as it was. One whose arguments do not read as a
    /// question never showed, so there is nothing to show again.
    pub fn stopped_question(&self) -> bool {
        self.open_turn().is_some_and(|turn| {
            turn.unanswered().iter().any(|call| {
                call.name == ASK_USER_QUESTION.name() && question::parse(&call.input).is_ok()
            })
        })
    }

    /// The newest turn, while the log has no conclusion for it.
    pub(super) fn open_turn(&self) -> Option<&HistoryTurn> {
        self.turns.last().filter(|turn| turn.outcome.is_none())
    }
}

/// The open turn as the machine that ran it held it, and what is still owed an
/// answer in it.
#[derive(Debug)]
pub struct StoppedTurn {
    pub user: Message,
    /// The turn's own steps, as messages.
    pub suffix: Vec<Message>,
    /// Where in `suffix` the request starts: past what a compaction in the
    /// turn took.
    pub suffix_start: usize,
    /// Where in `suffix` each step's results end.
    pub exchange_ends: Vec<usize>,
    pub unanswered: Vec<RecordedToolCall>,
    /// The copies its prompt's images are read from.
    pub copies: Vec<SavedCopy>,
}

/// `state`'s open turn, for a request to `model` on `active`.
pub fn stopped_turn(state: &DurableState, active: &Wire, model: &str) -> Option<StoppedTurn> {
    let turn = state.open_turn()?;
    let mut copies = Vec::new();
    let mut replayed = replay_steps(turn, active, model, Some(&mut copies));
    replayed.out.append(&mut replayed.pending);
    let mut messages = replayed.out.into_iter();
    let user = messages.next()?;
    let at = |step: usize| step.checked_sub(1).map_or(0, |last| replayed.after[last]);
    let covered = |checkpoint: &Checkpoint| {
        (checkpoint.covered_turns + 1 == state.turns.len()).then_some(checkpoint.covered_steps)
    };
    let owed: Vec<RecordedToolCall> = turn.unanswered().into_iter().cloned().collect();
    let answered = |call: &usize| owed.is_empty() || turn.results_end(*call) < turn.steps.len();
    Some(StoppedTurn {
        user,
        suffix: messages.collect(),
        suffix_start: at(state.checkpoint.as_ref().and_then(covered).unwrap_or(0)),
        exchange_ends: (0..turn.steps.len())
            .filter(|index| turn.calls_tools(*index))
            .filter(answered)
            .map(|call| at(turn.results_end(call)))
            .collect(),
        unanswered: owed,
        copies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::turn_messages;
    use crate::session::event::{
        EventEnvelope, SessionEvent, TurnConclusion, EVENT_SCHEMA_VERSION,
    };
    use serde_json::json;

    fn state(events: Vec<SessionEvent>) -> DurableState {
        let mut state = DurableState::empty_for_tests();
        let started = SessionEvent::SessionStarted {
            id: "s".to_string(),
            origin_workspace_root: "/w".to_string(),
            workspace_root: "/w".to_string(),
            model: "m".to_string(),
            permission_mode: "ask".to_string(),
            provider: None,
            forked_from: None,
        };
        for (event, seq) in std::iter::once(started).chain(events).zip(1..) {
            let frame = EventEnvelope {
                schema_version: EVENT_SCHEMA_VERSION,
                log_generation: "0".repeat(32),
                seq,
                event_id: format!("{seq:032x}"),
                timestamp_ms: 0,
                event,
            };
            super::super::apply(&mut state, &frame).expect("a valid log");
        }
        state
    }

    fn user(text: &str) -> SessionEvent {
        SessionEvent::UserMessage {
            text: text.to_string(),
        }
    }

    fn step(calls: &[(&str, &str)]) -> SessionEvent {
        SessionEvent::AssistantMessage {
            text: String::new(),
            tool_calls: calls
                .iter()
                .map(|(id, name)| RecordedToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    input: json!({"questions": [{"question": "Which?", "options": [
                        {"label": "One"}, {"label": "Two"}
                    ]}]}),
                })
                .collect(),
            raw_content: Vec::new(),
            responses_state: Vec::new(),
            wire: None,
            model: None,
        }
    }

    fn result(id: &str) -> SessionEvent {
        SessionEvent::ToolResult {
            call_id: id.to_string(),
            tool: "read_file".to_string(),
            ok: true,
            output: id.to_string(),
            ending: None,
            lines: None,
            change: None,
        }
    }

    #[test]
    fn only_a_question_of_the_open_turns_newest_step_is_one_the_session_was_left_at() {
        let question = ("q", "ask_user_question");
        let left = state(vec![
            user("u"),
            step(&[("a", "read_file"), question]),
            result("a"),
        ]);
        assert!(left.stopped_question());
        assert_eq!(left.turns[0].unanswered()[0].id, "q");
        // Answered; another tool; nothing asked; another turn since.
        for events in [
            vec![user("u"), step(&[question]), result("q")],
            vec![user("u"), step(&[("t", "terminal")])],
            vec![user("u")],
            vec![user("u"), step(&[question]), user("and on")],
        ] {
            assert!(!state(events).stopped_question());
        }
        // The one that was running, and what came after it.
        assert_eq!(answer(0, "terminal"), MAY_HAVE_RUN);
        assert_eq!(answer(1, "terminal"), NOT_RUN);
        assert_eq!(answer(1, "ask_user_question"), NOT_ANSWERED);
    }

    #[test]
    fn a_stopped_turn_is_what_its_machine_held_past_what_a_compaction_took() {
        let steer = SessionEvent::Steered {
            text: "quickly".to_string(),
            source: crate::session::SteerSource::User,
        };
        let mut events = vec![
            user("u"),
            step(&[("a", "read_file"), ("b", "read_file")]),
            result("a"),
            result("b"),
            steer,
            step(&[("c", "read_file")]),
            result("c"),
            step(&[("d", "terminal"), ("q", "ask_user_question")]),
        ];
        let held = |events: &[SessionEvent]| {
            let state = state(events.to_vec());
            let turn = stopped_turn(&state, &Wire::VercelGateway, "m").expect("an open turn");
            let owed: Vec<_> = turn.unanswered.iter().map(|call| call.id.clone()).collect();
            assert_eq!(turn.user, Message::user("u"));
            assert_eq!(owed, ["d", "q"]);
            // `a b | steer c | d q`: seven messages, two steps answered.
            assert_eq!(turn.suffix.len(), 7);
            assert_eq!(turn.exchange_ends, [3, 6]);
            turn.suffix_start
        };
        assert_eq!(held(&events), 0);
        // A compaction inside the turn took its first exchange: the log's
        // frames 2 to 5, before the steer.
        events.insert(
            7,
            SessionEvent::ContextCheckpoint {
                covers_through_seq: 5,
                compacted: Default::default(),
            },
        );
        assert_eq!(held(&events), 3);
    }

    #[test]
    fn a_compaction_past_a_turn_its_process_left_takes_every_turn_before_it() {
        let answered = |text: &str| {
            [
                user(text),
                SessionEvent::AssistantMessage {
                    text: format!("{text}!"),
                    tool_calls: Vec::new(),
                    raw_content: Vec::new(),
                    responses_state: Vec::new(),
                    wire: None,
                    model: None,
                },
                SessionEvent::TurnConcluded {
                    outcome: TurnConclusion::Final {
                        finish_reason: "stop".to_string(),
                        steps: 1,
                    },
                },
            ]
        };
        // As an older build left it: no conclusion between the second turn's
        // call and the third turn.
        let mut events = answered("one").to_vec();
        events.extend([user("two"), step(&[("t", "terminal")])]);
        events.extend(answered("three"));
        let before = state(events.clone());
        assert_eq!(before.turns[1].outcome, Some(TurnConclusion::left()));
        let said: Vec<String> = before
            .history_messages(Wire::VercelGateway, "m")
            .messages
            .iter()
            .map(Message::text)
            .collect();
        assert_eq!(said[0], "one");
        assert!(said.contains(&TURN_ABORTED.to_string()), "{said:?}");
        assert_eq!(said.last().map(String::as_str), Some("three!"));

        let covers_through_seq = before.last_event_seq;
        events.push(SessionEvent::ContextCheckpoint {
            covers_through_seq,
            compacted: Default::default(),
        });
        let after = state(events);
        assert!(after.uncovered_turns().is_empty(), "a turn is sent twice");
    }

    #[test]
    fn a_turn_left_before_the_model_wrote_anything_is_still_told_to_it() {
        // Its prompt went back to nobody, unlike that of a turn that failed.
        let left = state(vec![user("asked"), user("and again")]);
        assert!(!left.turns[0].answered_nothing());
        let said = turn_messages(&left.turns[0], &Wire::VercelGateway, "m", None);
        assert_eq!(
            said,
            [
                Message::user("asked"),
                Message::assistant(Some(ENDED_BEFORE_COMPLETION), Vec::new()),
                Message::user(TURN_ABORTED),
            ]
        );
    }
}
