//! `/fork`'s menu: where the fork ends, before one of the session's prompts or
//! at the session as it stands, in the band under the composer.
//!
//! Upstream's Fork menu (`vercel-labs/fx` v0.0.21; state `ForkMenu`,
//! `src/core/session/session_persistence.zig`, rows and key help
//! `src/ui/footer/fork_menu_presentation.zig`), in the slot `/model`'s menu
//! uses ([`super::model_menu`]): between the rule under the composer and the
//! bottom rule, with its own key help where the hint row was.
//!
//! Like `/effort`'s menu it is **not** a view of the composer: it reads no
//! search, and an edit to the composer closes it while the edit still applies
//! (`dismissActiveMenusForComposerEdit`, `app_input_runtime.zig`). Only the
//! keys [`ForkAction::of`] names are taken out of the stream.
//!
//! # What it looks like
//!
//! `Fork N` and what to do, a blank row, then each prompt under its number,
//! oldest first, in at most three rows, broken at its own line breaks and
//! after the last blank that fits, the third row of a longer one cut one cell
//! short and ended with `…` ([`message_layout`]). A blank row stands between
//! two of them. Under the newest is the row that forks the session as it
//! stands, which the menu opens on. The selected row is bold, the rest dim.
//! Up and Down stop at either end rather than wrap. At most six prompts'
//! worth of rows are shown; the window moves only as far as it must to keep
//! the selected row whole, and never starts on a blank one.
//!
//! Upstream asks after Enter whether the fork takes copies of the session's
//! subagents. xfx has none.
//!
//! # Where the text comes from
//!
//! A prompt is read back out of the session's log, which is a file: it reached
//! the band through the channel, which made it inert
//! ([`super::bridge`]'s `made_inert`), and each row is made so again here
//! before it is painted -- a tab drawn as the space upstream draws it, and no
//! character a terminal would obey.

use super::input::Action;
use super::theme::Palette;

/// The most rows one prompt is shown in (`max_message_layout_rows`,
/// `render_input.zig:439`).
const PROMPT_ROWS: usize = 3;

/// The header row, and the blank one under it.
const HEADER_ROWS: usize = 1;
const TOP_GAP_ROWS: usize = 1;

/// The most rows the menu is given: its header, six prompts of three rows with
/// a blank one under each, and the row below them (`max_inline_rows`).
const MOST_ROWS: u16 = (HEADER_ROWS + TOP_GAP_ROWS + 6 * (PROMPT_ROWS + 1) + 1) as u16;

/// What the header says beside the count, where it fits whole.
const SUBTITLE: &str = "Select a prompt to fork before";

/// A prompt with no text, such as a picture alone.
const EMPTY_PROMPT: &str = "(empty prompt)";

/// The row below the newest prompt, which forks the session as it stands.
const AS_IT_STANDS: &str = "Fork at this exact point";

/// The fewest cells of text beside a prompt's number; without them the
/// numbers go.
const LEAST_TEXT: usize = 4;

/// The band's rows the menu cannot have, before the composer's extra rows
/// are added to them (`inlinePickerRowBudgetCapped`'s `fixed_rows`,
/// `picker_presentation.zig:799`).
const FIXED_ROWS: u16 = 5;

/// The document rows left on any screen tall enough to have them
/// (`minimum_transcript_rows`, `picker_presentation.zig:800`).
const MINIMUM_TRANSCRIPT_ROWS: u16 = 5;

/// What ends the last row of a prompt that does not fit.
const ELLIPSIS: char = '\u{2026}';

/// What the hint row says while the menu is up, widest first
/// (`composeForkMenuHintRow`, `input_presentation.zig:714-720`). The fourth
/// is never reached once the third does not fit; upstream lists it, and so
/// does this.
const KEY_HELP: [&str; 5] = [
    "\u{2191}\u{2193} navigate     enter fork     esc close",
    "\u{2191}\u{2193} navigate  enter fork  esc close",
    "\u{2191}\u{2193} move  enter fork  esc",
    "enter fork  esc close",
    "enter esc",
];

/// One prompt a fork can start before: the turn it opened, counted from 1,
/// and what was typed (`Session.ForkPoint`, `session_adapter.zig:2383-2386`).
///
/// The text is the log's, the prompt as it was sent; the images it carried
/// are not part of it, as upstream puts back only the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForkPoint {
    pub(crate) turn: usize,
    pub(crate) prompt: String,
}

/// What the runtime answers a `/fork` with (`openForkMenu`,
/// `app_session_runtime.zig:2072-2096`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForkPoints {
    /// The conversation's log stopped taking what it was given, so what it
    /// holds is not what the screen shows: upstream's `/fork needs a saved
    /// session`.
    Unsaved,
    /// The prompts a fork can start before, oldest first -- none when nothing
    /// has been asked yet, which is upstream's `nothing to fork yet`.
    Points(Vec<ForkPoint>),
}

/// What one keystroke means to the menu.
///
/// Its own vocabulary, as [`super::model_menu::ModelAction`] is: the shell
/// translates, and a key the menu does not bind goes on to the composer --
/// where an edit closes the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForkAction {
    /// The row before, stopping at the oldest prompt. Up, `C-k`.
    Up,
    /// The row after, stopping at the one below the newest. Down, `C-j`.
    Down,
    /// A page of the composer's row cap, `true` for down, clamped as a step
    /// is (`move` clamps any delta, `app_session_runtime.zig:588-592`). Page
    /// Up and Page Down.
    Page(bool),
    /// Fork at the selected row (`submitForkMenuSelection`,
    /// `app_input_runtime.zig`). Enter.
    Fork,
}

impl ForkAction {
    /// What an ordinary decoded action means to the menu, and `None` for the
    /// keystrokes that go on to the composer.
    pub(crate) fn of(action: Action) -> Option<Self> {
        match action {
            // `C-k` and `C-j` walk it too (`routePickerControlByte` ->
            // `routeVisiblePickerMove` -> `routeForkMenuMove`,
            // `input_completion_runtime.zig:390-406`).
            Action::Up | Action::ControlK => Some(Self::Up),
            Action::Down | Action::ControlJ => Some(Self::Down),
            Action::PageUp => Some(Self::Page(false)),
            Action::PageDown => Some(Self::Page(true)),
            Action::Submit => Some(Self::Fork),
            _ => None,
        }
    }
}

/// The menu while it is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForkMenu {
    /// The prompts, oldest first.
    points: Vec<ForkPoint>,
    /// The selected row: a prompt's index, or their count for the row below
    /// the newest one.
    selected: usize,
    /// The first of the menu's lines shown, counted over every row's. Past the
    /// end when it opens, which shows the newest.
    window_start: usize,
}

impl ForkMenu {
    /// The menu over `points`, the row below the newest selected
    /// (`openForkMenu`, `app_session_runtime.zig`); `None` when there is none,
    /// which has no menu.
    pub(crate) fn open(points: Vec<ForkPoint>) -> Option<Self> {
        (!points.is_empty()).then_some(Self {
            selected: points.len(),
            points,
            window_start: usize::MAX,
        })
    }

    /// The prompt to fork before, or `None` on the row that forks the session
    /// as it stands (`forksAsItStands`).
    pub(crate) fn selected(&self) -> Option<&ForkPoint> {
        self.points.get(self.selected)
    }

    /// Moves the selection `delta` rows, stopping at either end, and the
    /// window only as far as it takes to show the selected row whole in
    /// `budget` rows of a `cols`-wide screen (`routeForkMenuMove`,
    /// `input_completion_runtime.zig`). Whether anything changed.
    pub(crate) fn step_by(&mut self, delta: i64, cols: u16, budget: u16) -> bool {
        // From the lines the screen shows, which are others once it shrank.
        self.window_start = self.first_line(cols, budget);
        let last = i64::try_from(self.points.len()).unwrap_or(i64::MAX);
        let at = i64::try_from(self.selected).unwrap_or(0);
        let next = usize::try_from(at.saturating_add(delta).clamp(0, last)).unwrap_or(0);
        let before = (self.selected, self.window_start);
        self.selected = next;
        self.window_start = self.first_line(cols, budget);
        before != (self.selected, self.window_start)
    }

    /// The rows the menu takes on a `cols`-wide screen `terminal_rows` tall
    /// whose composer is `input_extra` rows taller than one (`menuRowCount`,
    /// under `inlinePickerRowBudgetCapped`).
    pub(crate) fn height(&self, cols: u16, terminal_rows: u16, input_extra: u16) -> u16 {
        let budget = usize::from(row_budget(terminal_rows, input_extra));
        let head = head_rows(budget);
        let body = self.measure(cols).total.min(budget - head);
        u16::try_from(head + body).unwrap_or(u16::MAX)
    }

    /// The rows the band gives the menu's window on such a screen, whatever
    /// the menu holds: what a move scrolls against.
    pub(crate) fn budget(terminal_rows: u16, input_extra: u16) -> u16 {
        row_budget(terminal_rows, input_extra)
    }

    /// The menu's rows in `max_rows` rows of a `cols`-wide screen, top first
    /// (`composeForkMenuRow`): exactly as many as [`Self::height`] gave the
    /// band when `max_rows` is that height.
    pub(crate) fn rows(&self, cols: u16, max_rows: u16, palette: Palette) -> Vec<String> {
        let budget = usize::from(max_rows);
        let head = head_rows(budget);
        let total = self.measure(cols).total;
        let mut rows = vec![String::new(); head + total.min(budget - head)];
        if cols == 0 || rows.is_empty() {
            return rows;
        }
        if head > 0 {
            rows[0] = self.header(cols, palette);
        }
        let columns = Columns::of(self.points.len(), cols);
        let indent = " ".repeat(columns.indent);
        let start = self.first_line(cols, max_rows);
        let mut line = 0usize;
        for index in 0..=self.points.len() {
            line += usize::from(index > 0);
            let style = if index == self.selected {
                palette.subtitle()
            } else {
                palette.dim()
            };
            for (at, text) in self
                .layout(index, columns.text)
                .painted()
                .iter()
                .enumerate()
            {
                let slot = line.checked_sub(start).map(|slot| slot + head);
                if let Some(row) = slot.and_then(|slot| rows.get_mut(slot)) {
                    // The row below the newest prompt has no number.
                    let number = (at == 0 && index < self.points.len()).then_some(index + 1);
                    let number = columns.gutter(number);
                    *row = format!("{indent}{style}{number}{text}{}", palette.reset());
                }
                line += 1;
            }
        }
        rows
    }

    /// `Fork N`, and what to do where that fits whole (`composeHeaderRow`).
    fn header(&self, cols: u16, palette: Palette) -> String {
        let title = format!("Fork {}", self.points.len());
        let shown = super::frame::clip(&title, cols);
        let mut row = format!("{}{shown}{}", palette.subtitle(), palette.reset());
        if title.len() + 2 + SUBTITLE.len() <= usize::from(cols) {
            row.push_str(&format!("  {}{SUBTITLE}{}", palette.dim(), palette.reset()));
        }
        row
    }

    /// Row `index` in lines of `width` cells: a prompt, or below the newest
    /// what forks the session as it stands.
    fn layout(&self, index: usize, width: usize) -> Layout {
        let text = match self.points.get(index).map(|point| point.prompt.as_str()) {
            None => AS_IT_STANDS,
            Some(prompt) if prompt.trim_matches([' ', '\t', '\r', '\n']).is_empty() => EMPTY_PROMPT,
            Some(prompt) => prompt,
        };
        message_layout(text, width, PROMPT_ROWS)
    }

    /// The first line in view: [`Self::window_start`], moved only as far as it
    /// takes to show the whole selected row in a menu of `budget` rows, so the
    /// list scrolls at its edges, and past a blank one it would start on
    /// (`listWindowStart`).
    fn first_line(&self, cols: u16, budget: u16) -> usize {
        let lines = self.measure(cols);
        let budget = usize::from(budget);
        let height = (budget - head_rows(budget)).min(lines.total);
        let mut start = self.window_start.min(lines.total - height);
        if lines.selected_start < start {
            start = lines.selected_start;
        }
        if lines.selected_end > start + height {
            start = lines.selected_start.min(lines.selected_end - height);
        }
        start + usize::from(lines.gaps.binary_search(&start).is_ok())
    }

    /// How many lines the rows take, and where the selected one's and the
    /// blank ones are (`Lines.measure`).
    fn measure(&self, cols: u16) -> Lines {
        let columns = Columns::of(self.points.len(), cols);
        let mut lines = Lines::default();
        for index in 0..=self.points.len() {
            if index > 0 {
                lines.gaps.push(lines.total);
                lines.total += 1;
            }
            if index == self.selected {
                lines.selected_start = lines.total;
            }
            lines.total += self.layout(index, columns.text).rows.len();
            if index == self.selected {
                lines.selected_end = lines.total;
            }
        }
        lines
    }
}

/// The rows above the list in a menu of `budget`: the header where there are
/// two, and the blank row under it where there are three.
fn head_rows(budget: usize) -> usize {
    match budget {
        0 | 1 => 0,
        2 => HEADER_ROWS,
        _ => HEADER_ROWS + TOP_GAP_ROWS,
    }
}

/// The menu's lines, every row's in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Lines {
    total: usize,
    selected_start: usize,
    selected_end: usize,
    /// The blank ones between two rows, in order.
    gaps: Vec<usize>,
}

/// Where a row's number and its text stand on a `cols`-wide screen
/// (`Columns.of`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Columns {
    indent: usize,
    /// The cells of the number and the two after it, or none.
    number: usize,
    text: usize,
}

impl Columns {
    fn of(count: usize, cols: u16) -> Self {
        let width = usize::from(cols);
        let indent = if width > 4 { 2 } else { 0 };
        let margin = usize::from(width > 8);
        let gutter = count.to_string().len() + 2;
        let number = if width >= indent + gutter + LEAST_TEXT + margin {
            gutter
        } else {
            0
        };
        let text = width.saturating_sub(indent + number + margin).max(1);
        Self {
            indent,
            number,
            text,
        }
    }

    /// The number's cells: `number` on a prompt's first line, blank elsewhere.
    fn gutter(&self, number: Option<usize>) -> String {
        match number {
            Some(number) if self.number > 0 => {
                format!("{number:>digits$}  ", digits = self.number - 2)
            }
            _ => " ".repeat(self.number),
        }
    }
}

/// A prompt laid out in rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The rows' text, as cut from the prompt.
    rows: Vec<String>,
    /// The cells each row may take.
    width: usize,
    /// Whether the prompt went on past the last row.
    truncated: bool,
}

impl Layout {
    /// The rows as the menu paints them (`appendMessageLayoutRow`,
    /// `input_presentation.zig:80-96`): a tab drawn as a space, nothing in
    /// them a terminal would obey, each cut to the width -- the last one a
    /// cell short and ended with `…` when the prompt went on.
    fn painted(&self) -> Vec<String> {
        let count = self.rows.len();
        self.rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let ellipsis = self.truncated && index + 1 == count && self.width > 0;
                // A tab is a control character, so the channel's spelling
                // draws it as the space upstream draws it.
                let safe = super::bridge::inert(row);
                let budget = u16::try_from(self.width - usize::from(ellipsis)).unwrap_or(u16::MAX);
                let mut text = super::frame::clip(&safe, budget).to_string();
                if ellipsis {
                    text.push(ELLIPSIS);
                }
                text
            })
            .collect()
    }
}

/// `message` in at most `row_limit` rows of `width` cells
/// (`steering_message_layout`, `render_input.zig` v0.0.21, with no boundary to
/// wait for, and `promptLayout`'s cut of the last row's blanks).
///
/// A row ends at a line break -- `\n`, `\r` or `\r\n` -- or where the next
/// character would not fit: there, at the blanks that follow when it is one,
/// and otherwise back at the last blank of the row, when the row has one past
/// its first character. Lines of blanks alone take no row, and a row broken at
/// a blank ends at its last word. A tab is one cell. A prompt that goes on past the
/// last row, or a character too wide for a row of its own, ends the layout
/// with that row as it broke, but no further than where the cells it held
/// were still fewer than the width, so the `…` fits after it.
///
/// Upstream's own function, ported for this menu rather than shared with the
/// waiting-prompt banner, which still keeps the layout of the release it was
/// ported at (`super::shell`'s `banner_layout`).
pub(crate) fn message_layout(message: &str, width: usize, row_limit: usize) -> Layout {
    let bytes = message.as_bytes();
    let blank = |at: usize| matches!(bytes.get(at), Some(b' ' | b'\t'));
    let line_break = |at: usize| matches!(bytes.get(at), Some(b'\n' | b'\r'));
    let limit = row_limit.min(PROMPT_ROWS);
    let mut layout = Layout {
        rows: Vec::new(),
        width,
        truncated: false,
    };
    let text = skip_blank_lines(bytes, 0);
    let mut offset = if text == bytes.len() { 0 } else { text };
    while layout.rows.len() < limit {
        let start = offset;
        let mut used = 0usize;
        let mut ellipsis_end = start;
        let mut last_blank: Option<usize> = None;
        while offset < bytes.len() && !line_break(offset) {
            let Some(unit) = super::wrap::first_cluster(&message[offset..]) else {
                break;
            };
            let unit_width = if unit == "\t" {
                1
            } else {
                usize::from(super::wrap::width(unit))
            };
            if unit_width > width - used {
                break;
            }
            if blank(offset) {
                last_blank = Some(offset);
            }
            used += unit_width;
            offset += unit.len();
            if used < width {
                ellipsis_end = offset;
            }
        }
        let mut end = offset;
        let mut soft = blank(offset);
        while blank(offset) {
            offset += 1;
        }
        let hard = line_break(offset);
        if hard {
            offset = skip_blank_lines(bytes, past_line_break(bytes, offset));
        } else if !soft && offset < bytes.len() {
            if let Some(at) = last_blank.filter(|at| *at > start) {
                end = at;
                offset = at + 1;
                soft = true;
            }
        }
        if soft {
            let words = message[start..end].trim_end_matches([' ', '\t']).len();
            if words > 0 {
                end = start + words;
            }
        }
        layout.rows.push(message[start..end].to_string());
        if offset == bytes.len() {
            break;
        }
        if layout.rows.len() == limit || (!hard && end == start) {
            if let Some(last) = layout.rows.last_mut() {
                let cut = &message[start..end.min(ellipsis_end)];
                *last = cut.trim_end_matches([' ', '\t']).to_string();
            }
            layout.truncated = true;
            break;
        }
    }
    layout
}

/// The offset past the line break at `at`.
fn past_line_break(bytes: &[u8], at: usize) -> usize {
    let pair = bytes.get(at..at + 2) == Some(b"\r\n");
    at + 1 + usize::from(pair)
}

/// The offset past the lines of blanks alone that begin at `start`
/// (`skipBlankLines`).
fn skip_blank_lines(bytes: &[u8], start: usize) -> usize {
    let mut offset = start;
    loop {
        let blanks = bytes[offset..]
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        let end = offset + blanks;
        match bytes.get(end) {
            None => return end,
            Some(b'\n' | b'\r') => offset = past_line_break(bytes, end),
            Some(_) => return offset,
        }
    }
}

/// The rows a screen `terminal_rows` tall gives the menu when its composer is
/// `input_extra` rows taller than one (`inlinePickerRowBudgetCapped`,
/// `picker_presentation.zig:793-803`): what is left after the band's fixed
/// rows and five rows of document, at most [`MOST_ROWS`] and never none.
fn row_budget(terminal_rows: u16, input_extra: u16) -> u16 {
    terminal_rows
        .saturating_sub(FIXED_ROWS.saturating_add(input_extra))
        .saturating_sub(MINIMUM_TRANSCRIPT_ROWS)
        .clamp(1, MOST_ROWS)
}

/// What the hint row says while the menu is up, on a screen `cols` wide.
pub(crate) fn key_help(cols: u16) -> &'static str {
    super::picker::keys_that_fit(&KEY_HELP, cols)
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::theme::Mode;

    const PALETTE: Palette = Palette { mode: Mode::Dark };

    fn point(turn: usize, prompt: &str) -> ForkPoint {
        ForkPoint {
            turn,
            prompt: prompt.to_string(),
        }
    }

    fn menu(points: &[(usize, &str)], selected: usize) -> ForkMenu {
        let mut menu = ForkMenu::open(
            points
                .iter()
                .map(|(turn, text)| point(*turn, text))
                .collect(),
        )
        .expect("points");
        menu.selected = selected;
        menu
    }

    /// A row without its colours, and whether it is the selected style.
    fn read(row: &str) -> (String, bool) {
        let selected = row.contains(PALETTE.subtitle());
        let mut text = String::new();
        let mut chars = row.chars();
        while let Some(character) = chars.next() {
            if character == '\u{1b}' {
                for next in chars.by_ref() {
                    if next == 'm' {
                        break;
                    }
                }
                continue;
            }
            text.push(character);
        }
        (text, selected)
    }

    /// The menu's rows in `budget` rows of a `cols`-wide screen.
    fn shown(menu: &ForkMenu, cols: u16, budget: u16) -> Vec<(String, bool)> {
        let rows = menu.rows(cols, budget, PALETTE);
        rows.iter().map(|row| read(row)).collect()
    }

    /// Those rows' text, blanks at the end taken off.
    fn text(menu: &ForkMenu, cols: u16, budget: u16) -> Vec<String> {
        let rows = shown(menu, cols, budget);
        rows.iter()
            .map(|(row, _)| row.trim_end().to_string())
            .collect()
    }

    #[test]
    fn each_prompt_shows_in_at_most_three_rows_and_a_cut_one_ends_with_an_ellipsis() {
        // Upstream's own case (`fork_menu_presentation.zig` v0.0.21).
        let menu = menu(
            &[
                (
                    1,
                    "one two three four five six seven eight nine ten eleven twelve",
                ),
                (2, "short\nsecond line"),
            ],
            1,
        );
        assert_eq!(menu.height(20, 60, 0), 11);
        let rows = shown(&menu, 20, MOST_ROWS);
        assert_eq!(
            rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            [
                "Fork 2",
                "",
                "  1  one two three",
                "     four five six",
                "     seven eight\u{2026}",
                "",
                "  2  short",
                "     second line",
                "",
                "     Fork at this",
                "     exact point",
            ]
        );
        let bold = |at: &usize| rows[*at].1;
        assert_eq!((0..11).filter(bold).collect::<Vec<_>>(), [0, 6, 7]);
    }

    #[test]
    fn it_opens_under_the_newest_prompt_and_scrolls_only_past_an_edge() {
        // Upstream's own case (`fork_menu_presentation.zig` v0.0.21, D119).
        let mut menu = ForkMenu::open(vec![
            point(1, "first"),
            point(2, "second"),
            point(3, "third"),
        ])
        .expect("points");
        assert_eq!(menu.selected(), None, "the session as it stands");
        let rows = shown(&menu, 40, 9);
        assert_eq!(
            text(&menu, 40, 9),
            [
                "Fork 3  Select a prompt to fork before",
                "",
                "  1  first",
                "",
                "  2  second",
                "",
                "  3  third",
                "",
                "     Fork at this exact point",
            ]
        );
        let bold = |at: &usize| rows[*at].1;
        assert_eq!((0..9).filter(bold).collect::<Vec<_>>(), [0, 8]);
        // Five rows show two of them: moving up keeps them until the
        // selection passes the top, then the list scrolls -- and it stops at
        // the oldest.
        let tops = |menu: &ForkMenu| {
            let rows = text(menu, 40, 5);
            assert_eq!(rows[3], "");
            (rows[2].clone(), rows[4].clone())
        };
        let last = "     Fork at this exact point";
        assert_eq!(tops(&menu), ("  3  third".into(), last.into()));
        for (delta, turn, top, bottom) in [
            (-1, 3, "  3  third", last),
            (-1, 2, "  2  second", "  3  third"),
            (-1, 1, "  1  first", "  2  second"),
            (-1, 1, "  1  first", "  2  second"),
            (1, 2, "  1  first", "  2  second"),
        ] {
            menu.step_by(delta, 40, 5);
            assert_eq!(menu.selected().map(|point| point.turn), Some(turn));
            assert_eq!(tops(&menu), (top.to_string(), bottom.to_string()));
        }
        assert!(menu.step_by(-5, 40, 5));
        assert!(!menu.step_by(-1, 40, 5), "a step past the oldest");
        assert!(menu.step_by(9, 40, 5));
        assert_eq!(menu.selected(), None);
        assert!(!menu.step_by(1, 40, 5), "a step past the last row");
    }

    #[test]
    fn it_drops_what_does_not_fit_and_never_starts_on_a_blank_row() {
        // Upstream's own cases (`fork_menu_presentation.zig` v0.0.21).
        let few = menu(
            &[(1, "Fix login bug"), (2, "a\nb"), (3, "Update readme")],
            2,
        );
        assert_eq!(text(&few, 32, MOST_ROWS)[0], "Fork 3");
        let two = [
            "Fork 3  Select a prompt to fork before",
            "  3  Update readme",
        ];
        assert_eq!(text(&few, 80, 2), two);
        assert_eq!(text(&few, 80, 1), ["  3  Update readme"]);
        // Ten columns have no room for a number beside four cells of text.
        assert_eq!(text(&few, 9, 3)[2], "  Update");

        // Ten rows end at the last one, where the window would start on the
        // blank row above the second prompt: it starts on that prompt, and
        // the menu keeps its height.
        let long = format!("second prompt {}", "wraps across rows ".repeat(12));
        let opened = ForkMenu::open(vec![
            point(1, "first prompt"),
            point(2, &long),
            point(3, "third prompt"),
        ])
        .expect("points");
        let rows = text(&opened, 40, 10);
        assert_eq!(rows.len(), 10);
        assert!(rows[2].starts_with("  2  second prompt"), "{rows:?}");
        assert_eq!(rows[6], "  3  third prompt");
        assert_eq!(rows[8..], ["     Fork at this exact point", ""]);
    }

    #[test]
    fn a_prompts_blank_lines_take_no_row_and_one_with_no_text_says_so() {
        let menu = menu(
            &[(1, "\n \nLine one\n\n\nLine four\n"), (12, "   \n\t\n  ")],
            1,
        );
        let rows = text(&menu, 40, MOST_ROWS);
        let list = [
            "  1  Line one",
            "     Line four",
            "",
            "  2  (empty prompt)",
            "",
            "     Fork at this exact point",
        ];
        assert_eq!(rows[2..], list);
    }

    #[test]
    fn a_row_is_cut_where_the_ellipsis_still_fits_and_a_tab_is_one_cell() {
        // `steering_message_layout`: a third row that broke at a blank keeps
        // every character that leaves a cell for `…`; a tab counts one cell
        // and is drawn as a space; `\r\n` is one break.
        let layout = message_layout("aaaa bbbb cccc dddd eeee", 9, 3);
        assert_eq!(layout.rows, ["aaaa bbbb", "cccc dddd", "eeee"]);
        assert!(!layout.truncated);
        let layout = message_layout("aaaa bbbb cccc dddd eeee ffff gggg", 9, 3);
        assert_eq!(
            layout.painted(),
            ["aaaa bbbb", "cccc dddd", "eeee fff\u{2026}"]
        );
        let layout = message_layout("a\tb\r\nc", 9, 3);
        assert_eq!(layout.painted(), ["a b", "c"]);
        // A word wider than a row is cut at the row, and the last row a cell
        // short of it.
        let layout = message_layout("abcdefghijklmnopq", 5, 3);
        assert_eq!(layout.painted(), ["abcde", "fghij", "klmn\u{2026}"]);
        // A character too wide for a row of its own ends the layout there.
        let layout = message_layout("one   two", 5, 3);
        assert_eq!(layout.painted(), ["one", "two"]);
        let layout = message_layout("a\u{4e00}b", 1, 3);
        assert_eq!(layout.painted(), ["a", "\u{2026}"]);
        // Wide characters are two cells each.
        let layout = message_layout("\u{4e00}\u{4e01}\u{4e02}\u{4e03}", 5, 3);
        assert_eq!(layout.painted(), ["\u{4e00}\u{4e01}", "\u{4e02}\u{4e03}"]);
    }

    #[test]
    fn a_prompt_draws_nothing_a_terminal_would_obey() {
        // Read raw, with only this module's own three sequences taken out --
        // not through [`read`], whose skip from an ESC to the next `m` would
        // swallow the very sequence this looks for.
        let menu = menu(&[(1, "x\u{1b}]0;pwned\u{7}y\u{9b}31m\u{1b}[2Jz")], 0);
        let rows = menu.rows(80, MOST_ROWS, PALETTE);
        let payload = rows[2]
            .strip_prefix(&format!("  {}1  ", PALETTE.subtitle()))
            .and_then(|row| row.strip_suffix(PALETTE.reset()))
            .expect("the indent, the selected style, the number, the text, the reset");
        assert_eq!(payload, "x ]0;pwned y 31m [2Jz");
    }

    #[test]
    fn the_key_help_narrows_with_the_screen() {
        assert_eq!(
            key_help(120),
            "\u{2191}\u{2193} navigate     enter fork     esc close"
        );
        assert_eq!(
            key_help(35),
            "\u{2191}\u{2193} navigate  enter fork  esc close"
        );
        assert_eq!(key_help(24), "\u{2191}\u{2193} move  enter fork  esc");
        assert_eq!(key_help(5), "enter esc");
    }

    #[test]
    fn the_band_gives_it_at_most_six_prompts_of_rows_and_never_none() {
        assert_eq!((row_budget(40, 0), MOST_ROWS), (27, 27));
        assert_eq!(row_budget(36, 0), 26);
        assert_eq!(row_budget(12, 0), 2);
        assert_eq!(row_budget(5, 0), 1);
        assert_eq!(
            ForkMenu::open(vec![point(1, "x")])
                .expect("one")
                .height(120, 40, 0),
            5
        );
    }
}
