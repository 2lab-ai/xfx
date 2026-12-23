//! A compaction, on the row above the divider.
//!
//! Upstream shows a compaction there while it runs, and leaves one line of it
//! in the transcript when it has succeeded (`compactionProjection`,
//! `compactionDoneNotice`, `src/core/output/activity_status.zig:15-58@v0.0.21`):
//!
//! - while it runs, `• Compacting 23% (53s)`: how far its notes have come
//!   ([`Number`]), 100 only while the checkpoint is saved, and the time since
//!   it began -- the turn row's blinking marker, with no token count. Once the
//!   user has asked it to stop, `• Stopping compaction (54s)`;
//! - when it succeeds the row goes, and the transcript says how long it took;
//! - otherwise one sentence in its tone's grey (`compactionFeedbackLabel`).
//!   "No context to compact." and the busy refusal go after 1500 ms; a
//!   failure and a cancel stay until an Escape or the next submission
//!   dismisses them (`compaction_activity.zig:118-124`,
//!   `input_submit_runtime.zig:628-635`, `app_input_runtime.zig:3158`).
//!
//! The clock is the compaction's own, whatever started it; the turn it runs in
//! holds its own still meanwhile (`src/core/output/turn_clock.zig@v0.0.21`).

use std::time::{Duration, Instant};

use super::activity::{marked_row, spoken, Colours};
use crate::agent::compact::Progress;

/// How long "No context to compact." and the busy refusal stay
/// (`compaction_activity.zig:123`).
pub(crate) const TRANSIENT: Duration = Duration::from_millis(1500);

/// How a compaction ended (`compaction_activity.Outcome` and the failures
/// `compactionFeedbackLabel` tells apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Feedback {
    /// Saved: the row goes.
    Succeeded,
    /// Nothing older than the turns kept as they are, or no conversation.
    NoOp,
    /// A turn is running or a prompt is waiting.
    Busy,
    /// The user stopped it.
    Cancelled,
    /// It could not start: there is no provider to ask with these settings.
    NoCredential,
    /// It could not start for another reason.
    NotStarted,
    /// The notes could not be written, or the checkpoint could not be saved.
    Failed,
    /// Even compacting everything leaves a request the model cannot take.
    TooLarge,
    /// The checkpoint was written and whether it landed is not known.
    Unconfirmed,
}

/// The grey a feedback sentence is painted in (`activity_status.zig:29-35`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Neutral,
    Warning,
    Danger,
}

impl Feedback {
    /// Upstream's sentence, verbatim (`compactionFeedbackLabel`,
    /// `activity_status.zig:43-67`). Empty for a success, which shows
    /// nothing.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "",
            Self::NoOp => "No context to compact.",
            Self::Busy => "Wait for the active work to finish before compacting context.",
            Self::Cancelled => "Compaction cancelled. Try /compact again when ready.",
            Self::NoCredential => {
                "Compaction was not started. Check authentication and try /compact again."
            }
            Self::NotStarted => "Compaction was not started. Try /compact again.",
            Self::Failed => "Compaction failed. Try /compact again.",
            Self::TooLarge => {
                "Context is too large to compact. Choose a model with a larger context window."
            }
            Self::Unconfirmed => {
                "Compaction could not confirm saved context. Reopen the session before retrying."
            }
        }
    }

    pub(crate) fn tone(self) -> Tone {
        match self {
            Self::Busy => Tone::Warning,
            Self::NoCredential
            | Self::NotStarted
            | Self::Failed
            | Self::TooLarge
            | Self::Unconfirmed => Tone::Danger,
            Self::Succeeded | Self::NoOp | Self::Cancelled => Tone::Neutral,
        }
    }

    /// How long the sentence stays, or `None` for one that stays until it is
    /// dismissed.
    fn lifetime(self) -> Option<Duration> {
        match self {
            Self::NoOp | Self::Busy => Some(TRANSIENT),
            _ => None,
        }
    }
}

/// What the runtime tells the band about a compaction
/// (`super::bridge::UiEvent::Compaction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Update {
    /// One has been chosen and nothing is sent yet. `automatic` is a turn's.
    Began { automatic: bool },
    /// How far its notes have come.
    Notes(Progress),
    /// The notes are written, and the checkpoint is being saved.
    Saving,
    /// It is over.
    Settled(Feedback),
    /// A stop dropped it before the runtime took it, so it never began
    /// (`super::worker`'s `Queue::abandon`). Upstream's worker settles that
    /// one cancelled at the stop's own keystroke (`cancelActiveOperation` ->
    /// `cancelContextCompaction`,
    /// `src/core/app/input_interrupt_runtime.zig:77-90@481104fd`,
    /// `src/core/agent/worker_runtime.zig:1007-1009`), so a line sent after
    /// the stop has already taken its sentence away ([`Compaction::answered`]).
    /// One the runtime took ends with [`Self::Settled`], and a line sent while
    /// it is stopping takes nothing away: upstream's dismissal refuses an
    /// operation still running (`compaction_activity.zig:129-137`).
    Dropped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Saving,
    Stopping,
    Settled(Feedback),
}

/// The number on the row (`src/core/output/compaction_progress.zig@v0.0.21`).
///
/// The notes' own count moves only while the model writes them, and a model
/// reads first, for minutes where the conversation is long. So a request earns
/// a share of what is left of the row for the time it waits, always under half
/// of it, and its notes fill the rest. One sent again goes on from the number
/// the row shows.
#[derive(Debug, Clone, Copy, Default)]
struct Number {
    /// What the row showed when the request in flight was sent, in hundredths
    /// of a percent, and the notes' count then.
    floor: u64,
    base: u64,
    /// The notes' count now.
    notes: u64,
    /// When that request was sent, while none of its notes have come.
    asked: Option<Instant>,
    waited: Duration,
}

/// The most the row shows before the notes are saved.
const TOP: u64 = 99;
/// A wait's share of the room left approaches this, in ten-thousandths, and
/// is half of it after [`WAIT_HALF`].
const WAIT_SHARE: u64 = 5_000;
const WHOLE: u64 = 10_000;
const WAIT_HALF: Duration = Duration::from_secs(60);

impl Number {
    /// The band was settled at `now`, which is what a wait is measured by.
    fn seen(&mut self, now: Instant) {
        if let Some(asked) = self.asked {
            self.waited = self.waited.max(now.saturating_duration_since(asked));
        }
    }

    fn told(&mut self, progress: Progress, now: Instant) {
        match progress {
            Progress::Asked => {
                self.seen(now);
                self.floor = self.hundredths();
                self.base = self.notes;
                self.asked = Some(now);
                self.waited = Duration::ZERO;
            }
            Progress::Written(percent) => {
                let notes = u64::from(percent).min(TOP);
                if notes > self.notes {
                    self.seen(now);
                    self.notes = notes;
                    self.asked = None;
                }
            }
        }
    }

    /// The number, 0 to [`TOP`].
    fn shown(&self) -> u64 {
        self.hundredths() / 100
    }

    /// The same in hundredths, by one division, so that with no wait it is
    /// the notes' own count.
    fn hundredths(&self) -> u64 {
        let millis = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX / WHOLE);
        let waited = millis(self.waited);
        let wait = WAIT_SHARE * waited / (waited + millis(WAIT_HALF));
        let room = TOP * 100 - self.floor;
        // Nothing is left to write once every note is.
        let (written, span) = match TOP - self.base {
            0 => (0, 1),
            span => (self.notes - self.base, span),
        };
        self.floor + room * (wait * span + (WHOLE - wait) * written) / (WHOLE * span)
    }
}

/// The compaction the row is about, running or just ended.
#[derive(Debug, Clone)]
pub(crate) struct Compaction {
    automatic: bool,
    phase: Phase,
    number: Number,
    started: Instant,
    /// How long it ran, once it has ended.
    took: Duration,
    /// When its sentence goes, for one that goes by itself.
    expires: Option<Instant>,
    /// A line was sent while it was stopping ([`Self::answer`]).
    answered: bool,
}

impl Compaction {
    /// One that has begun and sent nothing yet.
    pub(crate) fn began(automatic: bool, now: Instant) -> Self {
        Self {
            automatic,
            phase: Phase::Running,
            number: Number::default(),
            started: now,
            took: Duration::ZERO,
            expires: None,
            answered: false,
        }
    }

    /// One that ended before it began: refused at the keystroke.
    pub(crate) fn refused(feedback: Feedback, now: Instant) -> Self {
        let mut compaction = Self::began(false, now);
        compaction.settle(feedback, now);
        compaction
    }

    /// Whether it is still running.
    pub(crate) fn active(&self) -> bool {
        !matches!(self.phase, Phase::Settled(_))
    }

    pub(crate) fn automatic(&self) -> bool {
        self.automatic
    }

    /// How far its notes have come.
    pub(crate) fn told(&mut self, progress: Progress, now: Instant) {
        self.number.told(progress, now);
    }

    /// Its notes are written and it is being saved.
    pub(crate) fn saving(&mut self) {
        if self.phase == Phase::Running {
            self.phase = Phase::Saving;
        }
    }

    /// The user has asked it to stop (`State.stopping`,
    /// `compaction_activity.zig:111-116`).
    pub(crate) fn stopping(&mut self) {
        if self.active() {
            self.phase = Phase::Stopping;
        }
    }

    /// Whether the user has asked it to stop and it has not said it did.
    pub(crate) fn stopped(&self) -> bool {
        self.phase == Phase::Stopping
    }

    /// A line has been sent while it is stopping. Nothing to take away yet;
    /// what it means depends on how it ends ([`Update::Dropped`]).
    pub(crate) fn answer(&mut self) {
        if self.stopped() {
            self.answered = true;
        }
    }

    /// Whether a line was sent while it was stopping.
    pub(crate) fn answered(&self) -> bool {
        self.answered
    }

    pub(crate) fn settle(&mut self, feedback: Feedback, now: Instant) {
        self.phase = Phase::Settled(feedback);
        self.took = now.saturating_duration_since(self.started);
        self.expires = feedback.lifetime().map(|lifetime| now + lifetime);
    }

    /// How long it ran, once it has ended.
    pub(crate) fn took(&self) -> Duration {
        self.took
    }

    /// The line one that succeeded leaves in the transcript, with the time
    /// its row showed last (`compactionDoneNotice`).
    pub(crate) fn done_line(&self) -> Option<String> {
        (self.phase == Phase::Settled(Feedback::Succeeded))
            .then(|| format!("Context compacted ({})", spoken(self.took)))
    }

    /// The band is settled at `now`.
    pub(crate) fn tick(&mut self, now: Instant) {
        self.number.seen(now);
    }

    /// Whether there is anything on the row (`Operation.visible`,
    /// `compaction_activity.zig:52-59`).
    pub(crate) fn visible(&self, now: Instant) -> bool {
        match self.phase {
            Phase::Settled(Feedback::Succeeded) => false,
            Phase::Settled(_) => self.expires.is_none_or(|expiry| now < expiry),
            _ => true,
        }
    }

    /// The row, or `None` when there is nothing on it.
    pub(crate) fn row(&self, now: Instant, phase: u8, cols: u16, colours: Colours) -> Option<Row> {
        if !self.visible(now) {
            return None;
        }
        let label = match self.phase {
            Phase::Running => format!("Compacting {}%", self.number.shown()),
            Phase::Saving => "Compacting 100%".to_string(),
            Phase::Stopping => "Stopping compaction".to_string(),
            Phase::Settled(feedback) => return Some(Row::Feedback(feedback)),
        };
        Some(Row::Running(marked_row(
            &label,
            now.saturating_duration_since(self.started),
            phase,
            cols,
            (0, 0),
            colours,
        )))
    }
}

/// What the row holds: a running compaction's painted label, or the
/// sentence it ended with, for the shell to paint in its tone's grey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Row {
    Running(String),
    Feedback(Feedback),
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Colours = Colours {
        mark: "<",
        label: "<",
        dim: "~",
        reset: ">",
    };

    fn running(compaction: &Compaction, now: Instant, phase: u8) -> String {
        match compaction.row(now, phase, 120, PLAIN) {
            Some(Row::Running(row)) => row,
            other => panic!("not running: {other:?}"),
        }
    }

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn every_compaction_counts_its_own_time_and_how_much_is_written() {
        // `activity_status.zig:362-388@v0.0.21`, manual or not.
        let began = Instant::now();
        for automatic in [false, true] {
            let mut compaction = Compaction::began(automatic, began);
            assert_eq!(
                running(&compaction, began, 0),
                "<\u{2022}>< Compacting 0% (0s)>"
            );
            compaction.told(Progress::Asked, began);
            compaction.told(Progress::Written(66), began);
            assert_eq!(
                running(&compaction, began + secs(62), 10),
                " < Compacting 66% (1m2s)>",
                "dark phase: the marker cell blank"
            );
            // Another model's reply, from its start: the row does not go back.
            compaction.told(Progress::Asked, began);
            compaction.told(Progress::Written(40), began);
            assert!(running(&compaction, began + secs(3600), 0).contains("Compacting 66% (1h0m0s)"));
            compaction.saving();
            assert!(running(&compaction, began, 0).contains("Compacting 100% (0s)"));
            compaction.stopping();
            assert!(running(&compaction, began + secs(2), 0).contains(" Stopping compaction (2s)"));
            // Stopped, it stays so whatever its request still says.
            compaction.told(Progress::Written(80), began);
            compaction.saving();
            assert!(running(&compaction, began + secs(2), 0).contains(" Stopping compaction (2s)"));
        }
    }

    #[test]
    fn a_wait_moves_the_number_less_than_half_of_the_room_left() {
        // `compaction_progress.zig:632-671@v0.0.21`, its numbers.
        let asked = Instant::now();
        let mut number = Number::default();
        number.told(Progress::Asked, asked);
        for (waited, shown) in [
            (Duration::ZERO, 0),
            (Duration::from_millis(1_249), 0),
            (Duration::from_millis(1_250), 1),
            (secs(10), 7),
            (secs(53), 23),
            (secs(60), 24),
            (secs(125), 33),
        ] {
            number.seen(asked + waited);
            assert_eq!(number.shown(), shown, "{waited:?}");
        }
        // Its notes fill what is left, and time alone no longer moves it.
        number.told(Progress::Written(1), asked + secs(125));
        assert_eq!(number.shown(), 34);
        number.seen(asked + secs(190));
        assert_eq!(number.shown(), 34);
        number.told(Progress::Written(50), asked + secs(200));
        assert_eq!(number.shown(), 66);
        // Not 100 before they are saved.
        for written in [99, 100] {
            number.told(Progress::Written(written), asked + secs(250));
            assert_eq!(number.shown(), 99);
        }
        // However long a model reads.
        let mut number = Number::default();
        number.told(Progress::Asked, asked);
        number.seen(asked + secs(400 * 24 * 3600));
        assert_eq!(number.shown(), 49);
    }

    #[test]
    fn a_request_sent_again_goes_on_from_the_number_on_the_row() {
        // `compaction_progress.zig:673-689@v0.0.21`.
        let asked = Instant::now();
        let mut number = Number::default();
        number.told(Progress::Asked, asked);
        number.told(Progress::Written(40), asked + secs(30));
        assert_eq!(number.shown(), 49);
        number.told(Progress::Asked, asked + secs(39));
        assert_eq!(number.shown(), 49);
        number.seen(asked + secs(99));
        assert_eq!(number.shown(), 62);
        number.told(Progress::Written(30), asked + secs(100));
        assert_eq!(number.shown(), 62, "a lower count changed it");
        number.told(Progress::Written(99), asked + secs(160));
        assert_eq!(number.shown(), 99);
    }

    #[test]
    fn the_number_never_falls_and_never_passes_ninety_nine() {
        // Every order of a request sent, a count and a wait, five deep.
        let start = Instant::now();
        for mut walk in 0..6_u32.pow(5) {
            let (mut number, mut now, mut last) = (Number::default(), start, 0);
            for _ in 0..5 {
                match walk % 6 {
                    0 => number.told(Progress::Asked, now),
                    1 => number.told(Progress::Written(3), now),
                    2 => number.told(Progress::Written(57), now),
                    3 => number.told(Progress::Written(100), now),
                    4 => now += Duration::from_millis(900),
                    _ => now += secs(200),
                }
                number.seen(now);
                walk /= 6;
                assert!(
                    (last..=99).contains(&number.shown()),
                    "{last} then {number:?}"
                );
                last = number.shown();
            }
        }
        // With no wait it is the notes' own count.
        let mut number = Number::default();
        for written in 0..100 {
            number.told(Progress::Written(written), start);
            assert_eq!(number.shown(), u64::from(written));
        }
    }

    #[test]
    fn only_a_compaction_that_succeeded_leaves_a_line_with_its_time() {
        let began = Instant::now();
        let line = |feedback, took| {
            let mut compaction = Compaction::began(true, began);
            assert_eq!(compaction.done_line(), None, "still running");
            compaction.settle(feedback, began + took);
            assert_eq!(compaction.took(), took);
            compaction.done_line()
        };
        assert_eq!(
            line(Feedback::Succeeded, Duration::from_millis(130_400)).as_deref(),
            Some("Context compacted (2m10s)")
        );
        assert_eq!(
            line(Feedback::Succeeded, Duration::from_millis(400)).as_deref(),
            Some("Context compacted (0s)")
        );
        for feedback in [
            Feedback::NoOp,
            Feedback::Busy,
            Feedback::Cancelled,
            Feedback::Failed,
            Feedback::Unconfirmed,
        ] {
            assert_eq!(line(feedback, secs(3)), None, "{feedback:?}");
        }
    }

    #[test]
    fn a_success_shows_nothing_and_the_refusals_go_after_a_second_and_a_half() {
        let now = Instant::now();
        let mut done = Compaction::began(false, now);
        done.settle(Feedback::Succeeded, now);
        assert!(!done.visible(now));
        for transient in [Feedback::NoOp, Feedback::Busy] {
            let refused = Compaction::refused(transient, now);
            assert!(refused.visible(now + Duration::from_millis(1499)));
            assert!(!refused.visible(now + TRANSIENT));
        }
        for lasting in [
            Feedback::Cancelled,
            Feedback::Failed,
            Feedback::NotStarted,
            Feedback::TooLarge,
        ] {
            let ended = Compaction::refused(lasting, now);
            assert!(
                ended.visible(now + Duration::from_secs(3600)),
                "{lasting:?}"
            );
        }
    }

    #[test]
    fn every_sentence_is_upstreams_in_its_tone() {
        let table = [
            (Feedback::NoOp, "No context to compact.", Tone::Neutral),
            (
                Feedback::Busy,
                "Wait for the active work to finish before compacting context.",
                Tone::Warning,
            ),
            (
                Feedback::Cancelled,
                "Compaction cancelled. Try /compact again when ready.",
                Tone::Neutral,
            ),
            (
                Feedback::NoCredential,
                "Compaction was not started. Check authentication and try /compact again.",
                Tone::Danger,
            ),
            (
                Feedback::NotStarted,
                "Compaction was not started. Try /compact again.",
                Tone::Danger,
            ),
            (
                Feedback::Failed,
                "Compaction failed. Try /compact again.",
                Tone::Danger,
            ),
            (
                Feedback::TooLarge,
                "Context is too large to compact. Choose a model with a larger context window.",
                Tone::Danger,
            ),
            (
                Feedback::Unconfirmed,
                "Compaction could not confirm saved context. Reopen the session before retrying.",
                Tone::Danger,
            ),
        ];
        for (feedback, label, tone) in table {
            assert_eq!(feedback.label(), label);
            assert_eq!(feedback.tone(), tone, "{feedback:?}");
        }
    }
}
