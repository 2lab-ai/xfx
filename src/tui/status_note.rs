//! A short note at the right of the status line that goes away by itself: what
//! a setting the person just changed is now, as `topic: value`.
//!
//! It tells of the keystroke and not of the conversation, so the document, the
//! full transcript and `/trace` never hold it (`src/core/output/status_note.zig`,
//! `showStatusNote`, `main.zig:4162-4168`, `vercel-labs/fx@1790ba8e6`). One
//! note shows at a time, and a newer one takes the older one's place.
//!
//! What a command refuses with its usage line, a save that failed and a level
//! or a model named in a sentence stay notices ([`super::notice`]), as they
//! are upstream.

use std::time::{Duration, Instant};

use super::notice::{Notice, Tone};
use super::theme::Palette;
use super::wrap;

/// How long a note shows (`status_note.zig:14`).
const SHOWN: Duration = Duration::from_millis(5000);
/// And one that says something failed or needs a look (`:16`).
const SHOWN_WARNING: Duration = Duration::from_millis(8000);
/// The longest note kept, in bytes (`:12`).
const MAX_BYTES: usize = 400;
/// The columns the model's line keeps beside a note, whatever the note says
/// (`min_hint_columns`, `input_presentation.zig:833`).
const KEPT_FOR_THE_MODEL: usize = 8;
/// The columns between a menu's keys and a note beside them, and the fewest a
/// note takes there (`:802-804`).
const MENU_GAP: usize = 4;
const MENU_NOTE: usize = 16;

/// One note and its clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusNote {
    text: String,
    warns: bool,
    /// When it goes. The clock starts at the first look ([`Self::over`]),
    /// which the loop takes in the same turn as the command.
    until: Option<Instant>,
}

impl StatusNote {
    /// `notice` on one row: its topic, then its lines with ` · ` between them
    /// (`namedText`, `Note.show`, `status_note.zig:27-53,107-115`). A model's
    /// name can be in it, so it is made inert here.
    pub(crate) fn of(notice: &Notice) -> Self {
        let lines: Vec<&str> = notice
            .body
            .split('\n')
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let mut text = notice.label();
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&lines.join(" \u{b7} "));
        let mut text = super::sanitize::terminal_safe(&text);
        text.truncate(text.floor_char_boundary(MAX_BYTES));
        Self {
            text,
            warns: matches!(notice.tone, Tone::Warning | Tone::Error),
            until: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Whether its time is up at `now`.
    pub(crate) fn over(&mut self, now: Instant) -> bool {
        let shown = if self.warns { SHOWN_WARNING } else { SHOWN };
        now >= *self.until.get_or_insert(now + shown)
    }

    /// What it is painted in: `red_style` when it warns, the dim grey
    /// otherwise (`addStatusNote`, `input_presentation.zig:813`).
    pub(crate) fn colour(&self, palette: Palette) -> &'static str {
        if self.warns {
            palette.danger()
        } else {
            palette.dim()
        }
    }

    /// The note cut to the room a status line `cols` wide has for it beside the
    /// shortest form of the model's (`fitStatusNote`, `:782-787`).
    pub(crate) fn fitted(&self, cols: u16) -> String {
        self.cut(usize::from(cols).saturating_sub(KEPT_FOR_THE_MODEL + 1))
    }

    /// `row`, a painted key help or a cue, with the note flush with the last
    /// column. With no room for both, the note has the row for its few
    /// seconds, unless the row must stay whole: a question's keys and the cue
    /// of a Ctrl+C that would leave (`addStatusNote`, `:806-830`).
    pub(crate) fn beside(&self, row: String, cols: u16, keep: bool, palette: Palette) -> String {
        let width = usize::from(cols);
        let used = usize::from(wrap::width(&row));
        if used + MENU_GAP + MENU_NOTE <= width {
            return self.flush(row, &self.cut(width - used - MENU_GAP), cols, palette);
        }
        if keep {
            return row;
        }
        format!(
            "{}{}{}",
            self.colour(palette),
            self.cut(width),
            palette.reset()
        )
    }

    /// `row`, a cue, with the note beside it only when both are whole
    /// (`layoutHintRow`'s `cut_too_far`, `:750-777`).
    pub(crate) fn beside_whole(&self, row: String, cols: u16, palette: Palette) -> String {
        let note = self.fitted(cols);
        if wrap::width(&row) + 1 + wrap::width(&note) > cols {
            return row;
        }
        self.flush(row, &note, cols, palette)
    }

    fn flush(&self, mut row: String, note: &str, cols: u16, palette: Palette) -> String {
        let taken = wrap::width(&row) + wrap::width(note);
        row.extend(std::iter::repeat_n(
            ' ',
            usize::from(cols.saturating_sub(taken)),
        ));
        row.push_str(self.colour(palette));
        row.push_str(note);
        row.push_str(palette.reset());
        row
    }

    /// The text in `room` cells, ending in `…` when it is cut (`cutNote`,
    /// `:790-800`).
    fn cut(&self, room: usize) -> String {
        if usize::from(wrap::width(&self.text)) <= room {
            return self.text.clone();
        }
        let Some(room) = room.checked_sub(1).filter(|room| *room > 0) else {
            return String::new();
        };
        let room = u16::try_from(room).unwrap_or(u16::MAX);
        format!("{}\u{2026}", super::frame::clip(&self.text, room))
    }
}

#[cfg(test)]
mod tests {
    use super::super::theme::Mode;
    use super::*;
    use crate::tui::theme::Drawn as _;

    const PALETTE: Palette = Palette { mode: Mode::Dark };

    fn note(notice: Notice) -> StatusNote {
        StatusNote::of(&notice)
    }

    #[test]
    fn a_note_shows_for_five_seconds_and_a_warning_for_eight() {
        // `status_note.zig:127-161@1790ba8e6`.
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (notice, last) in [
            (Notice::neutral("fast", "on"), 5_000),
            (Notice::new(Tone::Success, "", "done"), 5_000),
            (
                Notice::warning("permissions", "mode set to full access"),
                8_000,
            ),
            (Notice::error("", "Failed to build trace."), 8_000),
        ] {
            let mut note = note(notice);
            assert!(!note.over(start), "{note:?}");
            assert!(!note.over(at(last - 1)), "{note:?}");
            assert!(note.over(at(last)), "{note:?}");
        }
    }

    #[test]
    fn a_note_is_one_inert_row_of_topic_and_value() {
        assert_eq!(note(Notice::neutral("sound", "low")).text(), "sound: low");
        assert_eq!(
            note(Notice::neutral("", "Saved at /tmp/a.\n\n  It is long.\n")).text(),
            "Saved at /tmp/a. \u{b7} It is long."
        );
        assert_eq!(
            note(Notice::neutral(
                "effort",
                "a\u{1b}[2Jb\u{202e} has no levels"
            ))
            .text(),
            "effort: a\\x1b[2Jb\\u{202e} has no levels"
        );
        let long = note(Notice::neutral("theme", "\u{e9}".repeat(MAX_BYTES)));
        assert!(long.text().starts_with("theme: \u{e9}"));
        assert!(long.text().len() <= MAX_BYTES);
    }

    #[test]
    fn a_long_note_is_cut_and_leaves_the_model_eight_columns() {
        // `input_presentation.zig:2809-2823,790-800@1790ba8e6`.
        let long = note(Notice::neutral("trace", "x".repeat(200)));
        let fitted = long.fitted(80);
        assert_eq!(wrap::width(&fitted), 71);
        assert!(fitted.ends_with("x\u{2026}"));
        assert_eq!(long.fitted(9), "");
        assert_eq!(long.fitted(10), "");
        assert_eq!(note(Notice::neutral("fast", "on")).fitted(80), "fast: on");
    }

    #[test]
    fn a_note_stands_beside_a_menus_keys_or_takes_the_row_and_never_a_questions() {
        // `input_presentation.zig:3091-3133@1790ba8e6`.
        let keys = "\u{2191}\u{2193} navigate     enter use     esc close";
        let said = note(Notice::neutral(
            "",
            "the search takes only text, and the clipboard holds no text",
        ));
        let wide = said.beside(keys.to_string(), 120, false, PALETTE).drawn();
        assert!(wide.starts_with(keys));
        assert!(
            wide.ends_with("\u{1b}[38;5;245mthe search takes only text, and the clipboard holds no text\u{1b}[0m"),
            "{wide:?}"
        );
        assert_eq!(wrap::width(&wide), 120);
        let narrow = said.beside(keys.to_string(), 50, false, PALETTE);
        assert!(!narrow.contains("esc close"));
        assert!(narrow.contains("the search takes only text"));
        assert_eq!(wrap::width(&narrow), 50);
        assert_eq!(said.beside(keys.to_string(), 50, true, PALETTE), keys);
    }

    #[test]
    fn a_warning_beside_the_exit_cue_is_red_and_gives_way_when_it_does_not_fit() {
        // `input_presentation.zig:2886-2919@1790ba8e6`.
        let cue = "press ctrl+c again to exit";
        let short = note(Notice::warning("", "Copy failed."));
        assert_eq!(
            short.beside_whole(cue.to_string(), 80, PALETTE).drawn(),
            format!(
                "{cue}{}\u{1b}[38;5;252mCopy failed.\u{1b}[0m",
                " ".repeat(42)
            )
        );
        let long = note(Notice::warning("", "x".repeat(70)));
        assert_eq!(long.beside_whole(cue.to_string(), 80, PALETTE), cue);
    }
}
