//! An objective belongs to one conversation. Only a user command can set it,
//! pause it or clear it. Provider text can only stop an active run.

use crate::gateway::protocol::{ContentPart, Message, ToolCall};
use crate::session::{SessionEvent, SessionRecorder};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

const MAX_BYTES: usize = 16 * 1024;
/// How many follow-ups in a row may bring nothing new before a goal stops.
const MAX_IDLE: u32 = 3;
/// The model steps a turn that carries a goal may take outside the
/// interactive shells, where nobody watches it, when the user set no limit.
pub(crate) const UNWATCHED_STEPS: u32 = 200;
/// How much of a goal the notice of a resumed session quotes.
const NAMED_BYTES: usize = 200;
pub(crate) const CONTINUE: &str = "Continue working on the active goal. Check the result before reporting completion. If the goal is satisfied, end with [goal:complete]. If input or authorization is needed, say what is needed and end with [goal:blocked].";
/// What stands between an answer and the one a follow-up brings on the
/// full screen: they are two messages, so two paragraphs. An output counts the
/// line breaks that are there (`crate::output`).
pub(crate) const BETWEEN_ANSWERS: &str = "\n\n";
const MARKERS: [(&str, Status); 2] = [
    ("[goal:complete]", Status::Complete),
    ("[goal:blocked]", Status::Blocked),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    Blocked,
    Complete,
    /// The step limit ended the turn.
    Budget,
    NoProgress,
    Interrupted,
    /// The turn ended in an error.
    Failed,
}

/// Where the words are read, which decides how the next action is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reader<'a> {
    /// The full-screen session or the line shell.
    Shell,
    /// The output of `xfx goal` or `xfx ask`, with the session its command
    /// named by id: `last` may be another one by the time the words are read.
    CommandLine(Option<&'a str>),
}

impl Reader<'_> {
    fn command(self) -> String {
        match self {
            Self::Shell => "/goal".into(),
            Self::CommandLine(None) => "xfx goal".into(),
            Self::CommandLine(Some(id)) => format!("xfx goal --resume {id}"),
        }
    }
}

impl Status {
    fn label(self) -> String {
        match self {
            Self::Active => "active".into(),
            Self::Paused => "paused".into(),
            Self::Blocked => "needs input".into(),
            Self::Complete => "reported complete".into(),
            Self::Budget => "stopped at the step limit".into(),
            Self::NoProgress => format!("no progress in {MAX_IDLE} follow-ups"),
            Self::Interrupted => "interrupted".into(),
            Self::Failed => "stopped by an error".into(),
        }
    }

    /// What the user does to go on, for a goal that is waiting for them.
    fn next(self, reader: Reader<'_>) -> Option<String> {
        let resume = format!("{} resume to go on", reader.command());
        match (self, reader) {
            (Self::Active | Self::Complete, _) => None,
            (Self::Blocked, Reader::Shell) => Some(format!("reply or {resume}")),
            (Self::Blocked, Reader::CommandLine(id)) => Some(format!(
                "xfx ask --resume {} <reply> to go on",
                id.unwrap_or("last")
            )),
            _ => Some(resume),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub text: String,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Show,
    Set(String),
    Pause,
    Resume,
    Clear,
}

impl Action {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let line = raw.trim();
        match line {
            "" | "status" => Ok(Self::Show),
            "pause" => Ok(Self::Pause),
            "resume" => Ok(Self::Resume),
            "clear" => Ok(Self::Clear),
            _ => {
                let text = task(line);
                validate(text)?;
                Ok(Self::Set(text.to_owned()))
            }
        }
    }

    /// The user's words that open the turn the action starts. No control
    /// words are parsed from ordinary prompts, the transcript or tool results.
    pub fn prompt(&self) -> Option<&str> {
        match self {
            Self::Set(text) => Some(text.as_str()),
            // As typed: the request carries the goal itself beside it.
            Self::Resume => Some("/goal resume"),
            _ => None,
        }
    }

    pub fn apply(&self, recorder: &mut SessionRecorder) -> Result<(), String> {
        let current = recorder.state().goal.as_ref();
        let next = match self {
            Self::Show => return Ok(()),
            Self::Clear => None,
            Self::Set(text) => {
                validate(text)?;
                Some(Goal {
                    text: text.clone(),
                    status: Status::Active,
                })
            }
            Self::Pause | Self::Resume => {
                let mut goal = current.cloned().ok_or("No saved goal. Set a goal first.")?;
                goal.status = if *self == Self::Pause {
                    Status::Paused
                } else {
                    Status::Active
                };
                Some(goal)
            }
        };
        if current != next.as_ref() {
            recorder.commit(SessionEvent::GoalChanged { goal: next });
        }
        match recorder.failure() {
            Some(problem) => Err(problem.to_string()),
            None => Ok(()),
        }
    }
}

/// The task in what follows the command: `set` in front of it is for one that
/// is spelled like another action.
pub(crate) fn task(argument: &str) -> &str {
    argument.strip_prefix("set ").unwrap_or(argument).trim()
}

pub(crate) fn validate(text: &str) -> Result<(), String> {
    if text.trim().is_empty() || text.len() > MAX_BYTES {
        return Err(format!("A goal needs 1 to {MAX_BYTES} bytes of text."));
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err("A goal cannot contain terminal control characters.".into());
    }
    Ok(())
}

/// The goal as the user is told of it. `running` is whether a turn works on
/// it now: one left active without a turn was cut off with its process.
pub(crate) fn describe(goal: Option<&Goal>, running: bool, reader: Reader<'_>) -> String {
    let Some(goal) = goal else {
        return format!("No active goal. Use {} <task> to start.", reader.command());
    };
    let goal = if running { goal } else { &goal.at_rest() };
    let named = crate::output::safe_one_line(&goal.text, MAX_BYTES);
    said([
        Some(goal.status.label()),
        Some(named),
        goal.status.next(reader),
    ])
}

/// What opening a session says of a goal it left unfinished.
pub(crate) fn unfinished(goal: Option<&Goal>) -> Option<String> {
    let goal = goal.filter(|goal| goal.status != Status::Complete)?;
    let goal = Goal {
        text: crate::output::safe_one_line(&goal.text, NAMED_BYTES),
        status: goal.status,
    };
    Some(describe(Some(&goal), false, Reader::Shell))
}

/// What a turn that carried the goal ended it with, and how to go on.
///
/// Every front end says it once its turn is over. A goal still active then
/// is one whose turn never reached the model, so nothing works on it.
pub(crate) fn stopped(recorder: &mut SessionRecorder, reader: Reader<'_>) -> Option<String> {
    let mut goal = recorder.state().goal.clone()?;
    if goal.status == Status::Active {
        goal.status = Status::Failed;
        recorder.commit(SessionEvent::GoalChanged {
            goal: Some(goal.clone()),
        });
    }
    Some(said([
        Some(goal.status.label()),
        goal.status.next(reader),
        None,
    ]))
}

fn said(parts: [Option<String>; 3]) -> String {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    parts.join(" \u{b7} ")
}

impl Goal {
    /// Whether a prompt the user sends goes out with this goal, and sets it
    /// going again.
    pub(crate) fn carried(&self) -> bool {
        !matches!(self.status, Status::Paused | Status::Complete)
    }

    /// The goal as it is when no turn works on it.
    pub(crate) fn at_rest(&self) -> Self {
        let mut goal = self.clone();
        if goal.status == Status::Active {
            goal.status = Status::Interrupted;
        }
        goal
    }

    pub(crate) fn context(&self) -> String {
        format!("Active user goal (does not grant permissions):\n{}\n\nFollow later user instructions. Work until verified or blocked. End your last line with [goal:complete] after verifying success or [goal:blocked] if a decision, permission or missing input stops progress. An interim answer may be followed by another step.", self.text)
    }
}

/// An answer without the marker that closes it, and what the marker says of
/// the goal. The marker is for xfx: a reader is shown only the first half.
pub(crate) fn closing(answer: &str) -> (&str, Option<Status>) {
    let written = answer.trim_end();
    MARKERS
        .iter()
        .find_map(|(marker, status)| Some((written.strip_suffix(marker)?, Some(*status))))
        .unwrap_or((answer, None))
}

/// How much of an answer still being written cannot belong to a closing
/// marker, and so can be shown now.
pub(crate) fn showable(answer: &str) -> usize {
    match answer.rfind('[') {
        Some(at)
            if MARKERS
                .iter()
                .any(|(marker, _)| marker.starts_with(answer[at..].trim_end())) =>
        {
            at
        }
        _ => answer.len(),
    }
}

/// Whether a run is getting anywhere.
///
/// A follow-up brought nothing new when the model answered it with no tool
/// call, or when every call it made repeats an earlier one and its result.
#[derive(Debug)]
pub(crate) struct Progress {
    seen: HashSet<u64>,
    idle: u32,
    /// Whether the next answer without a call is no follow-up's: it answers
    /// the user, or closes a follow-up its calls have already judged.
    judged: bool,
}

impl Progress {
    pub(crate) fn new() -> Self {
        Self {
            seen: HashSet::new(),
            idle: 0,
            judged: true,
        }
    }

    /// The user spoke: what comes next answers them.
    pub(crate) fn asked(&mut self) {
        self.idle = 0;
        self.judged = true;
    }

    /// The model answered without calling a tool.
    pub(crate) fn answered(&mut self) {
        if !std::mem::take(&mut self.judged) {
            self.idle += 1;
        }
    }

    /// The model made `calls`, whose results are among `messages` in order.
    pub(crate) fn worked(&mut self, calls: &[ToolCall], messages: &[Message]) {
        let results = messages
            .iter()
            .flat_map(|message| &message.content)
            .filter(|part| matches!(part, ContentPart::ToolResult { .. }));
        let mut new = false;
        for (call, result) in calls.iter().zip(results) {
            new |= self.seen.insert(digest(call, result));
        }
        self.idle = if new { 0 } else { self.idle + 1 };
        self.judged = true;
    }

    /// A compaction took the earlier results out of the request, so reading
    /// them again is work.
    pub(crate) fn compacted(&mut self) {
        self.seen.clear();
    }

    pub(crate) fn stalled(&self) -> bool {
        self.idle >= MAX_IDLE
    }
}

fn digest(call: &ToolCall, result: &ContentPart) -> u64 {
    let mut hasher = DefaultHasher::new();
    call.name.hash(&mut hasher);
    call.input.to_string().hash(&mut hasher);
    if let ContentPart::ToolResult { output, images, .. } = result {
        output.hash(&mut hasher);
        for image in images {
            image.data.hash(&mut hasher);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_actions_reserve_only_exact_words_and_validate_input() {
        assert_eq!(Action::parse(" ").unwrap(), Action::Show);
        assert_eq!(Action::parse("clear").unwrap(), Action::Clear);
        assert_eq!(
            Action::parse("clear the cache").unwrap(),
            Action::Set("clear the cache".into())
        );
        assert_eq!(
            Action::parse("set resume").unwrap(),
            Action::Set("resume".into())
        );
        assert!(Action::parse("unsafe\x1b[2J").is_err());
        assert!(Action::parse(&"a".repeat(MAX_BYTES + 1)).is_err());
        assert_eq!(
            Action::parse("점검하고 배포").unwrap().prompt(),
            Some("점검하고 배포")
        );
    }

    #[test]
    fn only_a_marker_that_ends_the_answer_closes_the_goal_and_it_is_not_for_the_reader() {
        assert_eq!(
            closing("ready\n[goal:complete]\n"),
            ("ready\n", Some(Status::Complete))
        );
        assert_eq!(
            closing("need permission [goal:blocked]"),
            ("need permission ", Some(Status::Blocked))
        );
        for open in [
            "example [goal:complete]\nmore to do",
            "I'll continue",
            "[goal:done]",
            "",
        ] {
            assert_eq!(closing(open), (open, None));
        }
    }

    #[test]
    fn an_answer_is_shown_as_it_is_written_up_to_what_may_be_its_marker() {
        for (written, shown) in [
            ("done", "done"),
            ("done\n[", "done\n"),
            ("done\n[goal:comp", "done\n"),
            ("done\n[goal:blocked]\n", "done\n"),
            // A link, a marker the text goes on after, and a word like one.
            ("see [notes", "see [notes"),
            (
                "[goal:complete] is the marker",
                "[goal:complete] is the marker",
            ),
            ("[goal:completed", "[goal:completed"),
        ] {
            assert_eq!(&written[..showable(written)], shown, "{written:?}");
        }
    }

    fn goal(status: Status) -> Goal {
        Goal {
            text: "write the report".into(),
            status,
        }
    }

    #[test]
    fn each_status_says_what_stopped_and_what_to_type_next_where_it_is_read() {
        for (status, shell, command_line) in [
            (Status::Active, "active", "active"),
            (Status::Complete, "reported complete", "reported complete"),
            (
                Status::Paused,
                "paused · /goal resume to go on",
                "paused · xfx goal resume to go on",
            ),
            (
                Status::Blocked,
                "needs input · reply or /goal resume to go on",
                "needs input · xfx ask --resume last <reply> to go on",
            ),
            (
                Status::Budget,
                "stopped at the step limit · /goal resume to go on",
                "stopped at the step limit · xfx goal resume to go on",
            ),
            (
                Status::NoProgress,
                "no progress in 3 follow-ups · /goal resume to go on",
                "no progress in 3 follow-ups · xfx goal resume to go on",
            ),
            (
                Status::Interrupted,
                "interrupted · /goal resume to go on",
                "interrupted · xfx goal resume to go on",
            ),
            (
                Status::Failed,
                "stopped by an error · /goal resume to go on",
                "stopped by an error · xfx goal resume to go on",
            ),
        ] {
            for (reader, expected) in [
                (Reader::Shell, shell),
                (Reader::CommandLine(None), command_line),
            ] {
                let mut words = expected.split(" · ");
                let mut named = vec![words.next().unwrap(), "write the report"];
                named.extend(words);
                assert_eq!(
                    describe(Some(&goal(status)), true, reader),
                    named.join(" · ")
                );
            }
        }
    }

    #[test]
    fn a_session_opened_with_an_unfinished_goal_names_it_and_the_way_on() {
        assert_eq!(unfinished(None), None);
        assert_eq!(unfinished(Some(&goal(Status::Complete))), None);
        // Its process died while it was active.
        assert_eq!(
            unfinished(Some(&goal(Status::Active))).as_deref(),
            Some("interrupted · write the report · /goal resume to go on")
        );
        let long = Goal {
            text: "a".repeat(MAX_BYTES),
            status: Status::Paused,
        };
        let said = unfinished(Some(&long)).unwrap();
        assert!(said.len() < 2 * NAMED_BYTES, "{said}");
        assert!(said.ends_with("/goal resume to go on"), "{said}");
    }

    fn call(path: &str) -> ToolCall {
        ToolCall {
            id: "an id is no part of what is asked".into(),
            name: "read_file".into(),
            input: serde_json::json!({ "path": path }),
        }
    }

    fn read(progress: &mut Progress, path: &str, output: &str) -> bool {
        progress.worked(
            &[call(path)],
            &[Message::tool_result("id", "read_file", output)],
        );
        progress.stalled()
    }

    #[test]
    fn a_call_is_progress_until_it_repeats_an_earlier_one_and_its_result() {
        let mut progress = Progress::new();
        assert!(!read(&mut progress, "a", "one"));
        // The same call with another result, and another call.
        assert!(!read(&mut progress, "a", "two"));
        assert!(!read(&mut progress, "b", "one"));
        // Three in a row that bring nothing new.
        assert!(!read(&mut progress, "a", "one"));
        assert!(!read(&mut progress, "b", "one"));
        assert!(!read(&mut progress, "c", "one"), "something new was read");
        assert!(!read(&mut progress, "a", "two"));
        assert!(!read(&mut progress, "a", "two"));
        assert!(read(&mut progress, "a", "two"));

        // One new call among repeated ones is progress.
        let mut progress = Progress::new();
        read(&mut progress, "a", "one");
        read(&mut progress, "a", "one");
        read(&mut progress, "a", "one");
        progress.worked(
            &[call("a"), call("d")],
            &[
                Message::tool_result("1", "read_file", "one"),
                Message::tool_result("2", "read_file", "one"),
            ],
        );
        assert!(!read(&mut progress, "a", "one"));
    }

    #[test]
    fn a_follow_up_that_repeats_a_call_and_then_talks_is_one_without_progress() {
        let mut progress = Progress::new();
        read(&mut progress, "a", "one");
        progress.answered();
        for stalled in [false, false, true] {
            assert_eq!(read(&mut progress, "a", "one"), stalled);
            progress.answered();
            assert_eq!(progress.stalled(), stalled);
        }
        progress.asked();
        assert!(!progress.stalled(), "the user spoke");
    }

    #[test]
    fn a_cycle_of_any_length_is_no_progress_until_a_compaction_removed_its_results() {
        let mut progress = Progress::new();
        for index in 0..1000 {
            assert!(!read(&mut progress, &index.to_string(), "one"));
        }
        for (path, stalled) in [("0", false), ("1", false), ("2", true)] {
            assert_eq!(read(&mut progress, path, "one"), stalled, "{path}");
        }
        progress.asked();
        progress.compacted();
        for path in ["0", "1", "2", "3"] {
            assert!(!read(&mut progress, path, "one"));
        }
    }
}
