//! A screen that has changed size, until the document is on it again.
//!
//! What a terminal does with the rows it has when its size changes is its own:
//! some give rows back out of the scrollback, some add blank ones, one drops
//! the rows under its cursor before any other, and rows that are too long run
//! on over more. What the document owes such a screen depends on it -- a row
//! that went into the scrollback is not to be written again, and one that did
//! not is gone unless it is. So the terminal is asked where its cursor is
//! (`CSI 6n`), as upstream asks (`prepareResizeObservation`,
//! `src/ui/resize_runtime.zig:513@v0.0.21`): the band's own rows are known, and
//! every row over them is the document's or the scrollback's.
//!
//! And how large it is (`CSI 18t`), for the size a session is told can be one
//! the terminal has left already: tmux has a new size at once, and says so to
//! the program in it up to a quarter of a second later. Rows for the size
//! before would be written over ones that came back out of the scrollback.
//!
//! A terminal that did not answer at launch is not asked, one that takes longer
//! than [`WAIT`] is not waited for, and one that never answered is not asked
//! again. Then every row that was on the old
//! screen is written again: some can be in the scrollback twice, none is lost.

use std::time::{Duration, Instant};

use super::frame::Left;
use super::transcript::Held;

/// What the terminal is asked: how large its screen is, which not every one
/// says, and where its cursor is, which ends the answer.
pub(crate) const QUERY: &str = "\x1b[18t\x1b[6n";

/// What it says, rows before columns and both counted from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) cursor: (u16, u16),
    pub(crate) screen: Option<(u16, u16)>,
    /// How many times it has been asked since the question this answers.
    pub(crate) since: usize,
}

/// That the document was written for a screen of this size, until the terminal
/// has said which one it was on: it can have gone to another between its answer
/// and the rows. It is asked again right behind them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Proof {
    pub(crate) screen: (u16, u16),
    /// How many times it has been asked since.
    pub(crate) since: usize,
}

impl Proof {
    /// When it was on one of another size, `was`, none of those rows can be
    /// relied on: a taller screen does not scroll where they were to scroll it,
    /// a shorter one has them on its last row, a narrower one cuts them. And
    /// so many more: the rows of the document they went over, which had come
    /// back out of the scrollback of a taller one.
    pub(crate) fn slip(self, was: (u16, u16)) -> Option<usize> {
        (was != self.screen).then(|| usize::from(was.0.saturating_sub(self.screen.0)))
    }
}

/// How long an answer is waited for, with nothing written meanwhile, and how
/// much longer the size it says for the session to be told of.
const WAIT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cursor {
    /// To be asked.
    Ask,
    Asked(Instant),
    /// It is on a screen of a size the session is still to be told of.
    Behind(Instant),
    /// The row it is on, when the terminal said.
    Told(Option<u16>),
}

/// See the module.
#[derive(Debug, Clone)]
pub(crate) struct Resized {
    /// The rows and columns the document was last written for.
    from: (u16, u16),
    left: Option<Left>,
    /// Nothing says but a signal: the size is the one it was. A terminal can go
    /// to another size and back before it is asked, and then has moved its rows
    /// all the same.
    same: bool,
    cursor: Cursor,
}

impl Resized {
    pub(crate) fn new(from: (u16, u16), same: bool) -> Self {
        Self {
            from,
            left: None,
            same,
            cursor: Cursor::Told(None),
        }
    }

    /// The columns the rows on it were written at.
    pub(crate) fn cols(&self) -> u16 {
        self.from.1
    }

    /// Takes in one change of size: `left` is what was on the screen, unless an
    /// earlier change that nothing has been written since has said.
    pub(crate) fn changed(&mut self, left: Left, asks: bool) {
        let left = self.left.get_or_insert(left);
        self.cursor = if asks && left.says_where() {
            Cursor::Ask
        } else {
            Cursor::Told(None)
        };
    }

    /// Its size is another one than it was.
    pub(crate) fn is_new(&mut self) {
        self.same = false;
    }

    pub(crate) fn is_same(&self) -> bool {
        self.same
    }

    /// Whether nothing may be written until the terminal has said.
    pub(crate) fn waits(&self) -> bool {
        !matches!(self.cursor, Cursor::Told(_))
    }

    /// Whether the question has been written and not been answered.
    pub(crate) fn asked(&self) -> bool {
        matches!(self.cursor, Cursor::Asked(_))
    }

    /// Whether the question is to be written now, which it then is.
    pub(crate) fn asks(&mut self, now: Instant) -> bool {
        let asks = self.cursor == Cursor::Ask;
        if asks {
            self.cursor = Cursor::Asked(now + WAIT);
        }
        asks
    }

    /// The question did not reach the terminal.
    pub(crate) fn refused(&mut self) {
        self.cursor = Cursor::Ask;
    }

    /// Whether the terminal has been waited for long enough by `now`.
    pub(crate) fn over(&self, now: Instant) -> bool {
        matches!(self.cursor, Cursor::Asked(until) | Cursor::Behind(until) if now >= until)
    }

    /// The terminal said a size that is not the session's.
    pub(crate) fn behind(&mut self) {
        if let Cursor::Asked(until) = self.cursor {
            self.cursor = Cursor::Behind(until + WAIT);
        }
    }

    /// Whether what the terminal says -- where its cursor is, or nothing in
    /// time -- leaves the screen as it was.
    pub(crate) fn untouched(&self, cursor: Option<(u16, u16)>) -> bool {
        self.same
            && match (&self.left, cursor) {
                (Some(left), Some(cursor)) => left.still_at(cursor),
                _ => true,
            }
    }

    /// Takes the answer, or that there is none.
    pub(crate) fn told(&mut self, cursor: Option<(u16, u16)>) {
        self.cursor = Cursor::Told(cursor.map(|(row, _)| row));
    }

    /// How much of the document a screen of `rows` by `cols` still has.
    pub(crate) fn held(&self, rows: u16, cols: u16) -> Held {
        let measured = match (&self.left, self.cursor) {
            (Some(left), Cursor::Told(Some(row))) => left.over_the_band(row, cols),
            _ => None,
        };
        match measured {
            Some(held) => Held::Measured(held),
            None => Held::Written {
                rows: self.left.as_ref().map_or(0, Left::document),
                grown: usize::from(rows.saturating_sub(self.from.0)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_over_the_band_is_counted_from_where_the_cursor_is() {
        // Ten rows of the document, and a band whose first row is as wide as
        // the screen: its composer is on row 12, and the caret at column 31.
        let left = Left::new((12, 31), vec![80], 10);
        let held = |row, rows, cols| {
            let mut resized = Resized::new((24, 80), false);
            resized.changed(left.clone(), true);
            assert!(resized.waits());
            assert!(resized.asks(Instant::now()) && !resized.asks(Instant::now()));
            resized.told(Some((row, 1)));
            resized.held(rows, cols)
        };
        // Nothing moved, two rows went, five came back.
        assert_eq!(held(12, 24, 80), Held::Measured(10));
        assert_eq!(held(10, 20, 80), Held::Measured(8));
        assert_eq!(held(17, 30, 80), Held::Measured(15));
        // At thirty columns the rule takes three rows, and the composer's row
        // two, with the caret on the second.
        assert_eq!(held(16, 24, 30), Held::Measured(11));
        // All of it went, and some of the band.
        assert_eq!(held(1, 4, 80), Held::Measured(0));
    }

    #[test]
    fn a_terminal_that_says_nothing_has_what_was_written() {
        let now = Instant::now();
        let mut resized = Resized::new((24, 80), false);
        resized.changed(Left::new((12, 1), vec![80], 10), true);
        assert!(resized.asks(now));
        assert!(!resized.over(now) && resized.over(now + WAIT));
        // A second change before the first was answered: what was on the
        // screen is still what was written on it.
        resized.changed(Left::default(), true);
        assert!(resized.asks(now));
        resized.told(None);
        assert!(!resized.waits());
        assert_eq!(resized.held(30, 80), Held::Written { rows: 10, grown: 6 });

        // One that cannot be measured is not asked.
        let mut resized = Resized::new((24, 80), false);
        resized.changed(Left::default(), true);
        assert!(!resized.waits());
        assert_eq!(resized.held(20, 80), Held::Written { rows: 0, grown: 0 });
    }

    #[test]
    fn a_size_that_came_back_is_a_change_only_if_the_cursor_moved() {
        let mut same = Resized::new((24, 80), true);
        same.changed(Left::new((12, 31), vec![80], 10), true);
        assert!(same.untouched(Some((12, 31))) && same.untouched(None));
        assert!(!same.untouched(Some((14, 31))));
        same.is_new();
        assert!(!same.untouched(Some((12, 31))));
    }
}
