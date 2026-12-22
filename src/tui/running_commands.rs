//! What the hint row says of commands that go on after the call that started
//! them, and for how long the oldest has.
//!
//! fx v0.0.21 says its other background work in the same place and the same
//! way: dim, on the right, in a shorter form where the row is short, and not at
//! all rather than over the model (`backgroundNote`, `vercel-labs/fx@v0.0.21
//! src/ui/footer/input_presentation.zig:646-745`). It says nothing there of a
//! shell command, so somebody whose turn has ended cannot see that one runs.
//!
//! A command a call is still waiting for is not here: the activity row says
//! that one.

use std::time::{Duration, Instant};

pub(crate) use super::activity::spoken;
use super::hint::SEPARATOR;
use super::wrap::width;
use crate::tools::commands::Live;

/// How often the commands are asked after. The clock shows seconds.
const REFRESH: Duration = Duration::from_millis(250);

/// How many cells of a command the row shows.
const COMMAND_CELLS: u16 = 32;

#[derive(Debug, Default)]
pub(crate) struct RunningCommands {
    /// What may be said, the longest first; nothing while nothing runs.
    forms: Vec<String>,
    asked: Option<Instant>,
}

impl RunningCommands {
    /// Asks what runs, if it is time to; true when what the row says changed.
    pub(crate) fn refresh(&mut self, now: Instant, live: impl FnOnce() -> Vec<Live>) -> bool {
        let fresh = |asked| now.saturating_duration_since(asked) < REFRESH;
        if self.asked.is_some_and(fresh) {
            return false;
        }
        self.asked = Some(now);
        let forms = forms(&live());
        let changed = forms != self.forms;
        self.forms = forms;
        changed
    }

    /// The most of `status` and this that `room` cells hold, or nothing. The
    /// status goes first and stays longest: it names a key to press.
    pub(crate) fn beside(&self, status: Option<&str>, room: usize) -> Option<String> {
        let joined = self.forms.iter().map(|form| match status {
            Some(status) => format!("{status}{SEPARATOR}{form}"),
            None => form.clone(),
        });
        joined
            .into_iter()
            .find(|text| usize::from(width(text)) <= room)
    }
}

fn forms(live: &[Live]) -> Vec<String> {
    let Some(oldest) = live.iter().map(|command| command.elapsed).max() else {
        return Vec::new();
    };
    let time = spoken(oldest);
    match live {
        [one] => {
            let cut = super::frame::clip(&one.command, COMMAND_CELLS);
            let mark = if cut.len() < one.command.len() {
                "\u{2026}"
            } else {
                ""
            };
            vec![
                format!("running {cut}{mark} ({time})"),
                format!("1 command ({time})"),
            ]
        }
        many => vec![
            format!("{} commands running ({time})", many.len()),
            format!("{} commands ({time})", many.len()),
        ],
    }
}

/// What a turn that has ended says of the commands it leaves running, or
/// nothing: `npm run dev (2m5s) \u{b7} it ends with this session`.
pub(crate) fn left_behind(live: &[Live]) -> Option<String> {
    let listed: Vec<String> = live
        .iter()
        .map(|command| format!("{} ({})", command.command, spoken(command.elapsed)))
        .collect();
    let end = match listed.len() {
        0 => return None,
        1 => "it ends with this session",
        _ => "they end with this session",
    };
    Some(format!("{}{SEPARATOR}{end}", listed.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(command: &str, seconds: u64) -> Live {
        Live {
            command: command.to_string(),
            elapsed: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn the_row_says_the_most_that_fits_and_never_cuts_a_status() {
        let mut shown = RunningCommands::default();
        let start = Instant::now();
        assert!(!shown.refresh(start, Vec::new));
        assert_eq!(shown.beside(None, 120), None);

        // Not before it is time, and then at once.
        let one = || vec![live("npm run dev", 125)];
        assert!(!shown.refresh(start + REFRESH / 2, one));
        assert!(shown.refresh(start + REFRESH, one));
        assert!(!shown.refresh(start + 2 * REFRESH, one), "nothing changed");
        let at = |room| shown.beside(None, room);
        assert_eq!(at(26).as_deref(), Some("running npm run dev (2m5s)"));
        assert_eq!(at(25).as_deref(), Some("1 command (2m5s)"));
        assert_eq!(at(15), None);
        let status = Some("proj is waiting for approval \u{b7} /mcp");
        assert_eq!(
            shown.beside(status, 60).as_deref(),
            Some("proj is waiting for approval \u{b7} /mcp \u{b7} 1 command (2m5s)")
        );
        assert_eq!(shown.beside(status, 40), None);

        // The clock is the oldest's.
        let two = || vec![live("npm run dev", 185), live("cargo test", 3)];
        assert!(shown.refresh(start + 3 * REFRESH, two));
        let at = |room| shown.beside(None, room);
        assert_eq!(at(80).as_deref(), Some("2 commands running (3m5s)"));
        assert_eq!(at(20).as_deref(), Some("2 commands (3m5s)"));
        assert!(shown.refresh(start + 4 * REFRESH, Vec::new));
        assert_eq!(shown.beside(None, 80), None);
    }

    #[test]
    fn a_long_command_is_cut_and_a_turns_end_names_each_one() {
        let long = "a".repeat(40);
        assert_eq!(
            forms(&[live(&long, 1)])[0],
            format!("running {}\u{2026} (1s)", "a".repeat(32))
        );
        assert_eq!(left_behind(&[]), None);
        assert_eq!(
            left_behind(&[live("npm run dev", 30)]).as_deref(),
            Some("npm run dev (30s) \u{b7} it ends with this session")
        );
        assert_eq!(
            left_behind(&[live("a", 30), live("b", 2)]).as_deref(),
            Some("a (30s), b (2s) \u{b7} they end with this session")
        );
    }
}
