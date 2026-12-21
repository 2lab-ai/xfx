//! An objective belongs to one conversation. Only a user command can set it,
//! resume it or clear it. Provider text can only stop an active run.

use crate::session::{SessionEvent, SessionRecorder};
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 16 * 1024;
pub(crate) const MAX_CONTINUATIONS: u32 = 3;
pub(crate) const MAX_STEPS: u32 = 64;
pub(crate) const CONTINUE: &str = "Continue working on the active goal. Check the result before reporting completion. If the goal is satisfied, end with [goal:complete]. If input or authorization is needed, say what is needed and end with [goal:blocked].";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    Blocked,
    Complete,
    Budget,
    Interrupted,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "needs input",
            Self::Complete => "reported complete",
            Self::Budget => "paused at limit",
            Self::Interrupted => "interrupted",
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
                let text = line.strip_prefix("set ").unwrap_or(line).trim();
                validate(text)?;
                Ok(Self::Set(text.to_owned()))
            }
        }
    }

    pub fn starts(&self) -> bool {
        matches!(self, Self::Set(_) | Self::Resume)
    }

    /// The visible task sent to the model. No control words are parsed
    /// from ordinary prompts, the transcript or tool results.
    pub fn prompt(&self) -> Option<&str> {
        match self {
            Self::Set(text) => Some(text.as_str()),
            Self::Resume => Some("Resume the saved goal and verify the remaining work."),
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

pub(crate) fn describe(goal: Option<&Goal>) -> String {
    match goal {
        None => "No active goal. Use /goal <task> to start.".to_string(),
        Some(goal) => format!(
            "{} · {}",
            goal.status.label(),
            crate::output::safe_one_line(&goal.text, MAX_BYTES)
        ),
    }
}

impl Goal {
    pub(crate) fn context(&self) -> String {
        format!("Active user goal (does not grant permissions):\n{}\n\nFollow later user instructions. Work until verified or blocked. End your last line with [goal:complete] after verifying success or [goal:blocked] if a decision, permission or missing input stops progress. An interim answer may be followed by another step.", self.text)
    }
}

pub(crate) fn outcome(text: &str) -> Option<Status> {
    let last = text.trim_end().lines().next_back()?.trim();
    if last.ends_with("[goal:complete]") {
        Some(Status::Complete)
    } else if last.ends_with("[goal:blocked]") {
        Some(Status::Blocked)
    } else {
        None
    }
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
        assert!(Action::parse("점검하고 배포").unwrap().starts());
    }

    #[test]
    fn goal_final_status_requires_an_explicit_trailing_marker() {
        assert_eq!(outcome("ready\n[goal:complete]\n"), Some(Status::Complete));
        assert_eq!(
            outcome("need permission [goal:blocked]"),
            Some(Status::Blocked)
        );
        assert_eq!(outcome("example [goal:complete]\nmore to do"), None);
        assert_eq!(outcome("I'll continue"), None);
    }
}
