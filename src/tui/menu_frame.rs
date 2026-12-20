//! Shared fixed-height list for slash and skills. Measurements include the
//! whole filtered catalog, so paging cannot move a column horizontally.
//! Reference behavior measured against fx v0.0.20 in a 40x120 terminal.

use super::picker::{cells, edge_start, ellipsized, pad_to};
use super::sanitize::spelled;
use super::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Layout {
    pub rows: u16,
    pub window: Window,
    pub visible: u16,
    header: bool,
    hidden: usize,
}

impl Layout {
    pub fn new(count: usize, selected: usize, start: usize, rows: u16) -> Self {
        let header = rows > 2;
        let slots = if header { rows - 2 } else { rows };
        let visible = if slots > 1 && count > usize::from(slots) {
            slots - 1
        } else {
            slots.min(u16::try_from(count).unwrap_or(u16::MAX))
        };
        let start = edge_start(start, count, selected, visible);
        let end = start + usize::from(visible);
        Self {
            rows,
            header,
            window: Window { start, end },
            visible,
            hidden: count - end,
        }
    }
}

/// At most one terminal row. A catalog label can contain untrusted text.
fn safe(value: &str) -> std::borrow::Cow<'_, str> {
    let text = &value[..value.floor_char_boundary(4096)];
    if text.contains(['\t', '\r', '\n']) {
        return super::sanitize::terminal_safe(&text.replace(['\t', '\r', '\n'], " ")).into();
    }
    spelled(text, false)
}

pub(super) fn title(label: &str, tab: Option<&str>, cols: u16, palette: Palette) -> String {
    let max = usize::from(cols.saturating_sub(1));
    if max == 0 {
        return String::new();
    }
    let label = ellipsized(&safe(label), max);
    let mut row = format!("{}{}{}", palette.dim(), label, palette.reset());
    let room = max.saturating_sub(cells(&label) + 7);
    if let Some(tab) = tab.filter(|_| room > 0) {
        row.push_str(&format!(
            "   {}< {} >{}",
            palette.subtitle(),
            ellipsized(&safe(tab), room),
            palette.reset()
        ));
    }
    row
}

pub(super) fn message(text: &str, cols: u16, palette: Palette) -> String {
    let max = usize::from(cols.saturating_sub(1));
    if max == 0 || text.is_empty() {
        return String::new();
    }
    let indent = if max > 2 { "  " } else { "" };
    format!(
        "{}{indent}{}{}",
        palette.dim(),
        ellipsized(&safe(text), max - indent.len()),
        palette.reset()
    )
}

/// Items expose a name, description or scope, and optional metadata.
pub(super) struct Frame<'a> {
    pub title: &'a str,
    pub tab: Option<&'a str>,
    pub selected: usize,
    pub layout: Layout,
    pub empty: [&'a str; 2],
    pub flex_description: bool,
}

impl Frame<'_> {
    pub fn paint<'a>(
        &self,
        count: usize,
        item: impl Fn(usize) -> [&'a str; 3],
        cols: u16,
        palette: Palette,
    ) -> Vec<String> {
        let layout = self.layout;
        let mut rows = vec![String::new(); usize::from(layout.rows)];
        if cols <= 1 || rows.is_empty() {
            return rows;
        }
        let mut at = 0;
        if layout.header {
            rows[0] = title(self.title, self.tab, cols, palette);
            at = 2;
        }
        if count == 0 {
            for (row, text) in rows[at..].iter_mut().zip(self.empty) {
                *row = message(text, cols, palette);
            }
            return rows;
        }
        let budget = usize::from(cols - 1);
        let indent = if budget > 2 { 2 } else { 0 };
        let room = budget - indent;
        let mut widths = [0; 3];
        for i in 0..count {
            for (width, value) in widths.iter_mut().zip(item(i)) {
                *width = (*width).max(cells(&safe(value)));
            }
        }
        let required = |w: [usize; 3], gap| {
            let used = w.iter().filter(|&&n| n != 0).count();
            w.iter().sum::<usize>() + used.saturating_sub(1) * gap
        };
        let mut gap = 6;
        while gap > 2 && required(widths, gap) > room {
            gap -= 1;
        }
        if self.flex_description && widths[1] > 0 && required(widths, gap) > room {
            if widths[1].saturating_sub(required(widths, gap) - room) < 16 {
                widths[2] = 0;
            }
            widths[1] = widths[1].saturating_sub(required(widths, gap).saturating_sub(room));
        }
        let last = widths.iter().rposition(|&n| n != 0);
        for i in layout.window.start..layout.window.end {
            let style = if i == self.selected {
                palette.subtitle()
            } else {
                palette.dim()
            };
            let mut line = format!("{style}{}", " ".repeat(indent));
            let mut x = indent;
            for (col, value) in item(i).into_iter().enumerate() {
                if widths[col] == 0 || x >= budget {
                    continue;
                }
                if !value.is_empty() {
                    pad_to(&mut line, x);
                    let left = budget - x;
                    let cap = if Some(col) == last {
                        left
                    } else {
                        left.min(widths[col])
                    };
                    line.push_str(&ellipsized(&safe(value), cap));
                }
                x += widths[col] + gap;
            }
            line.push_str(palette.reset());
            rows[at] = line;
            at += 1;
        }
        if layout.hidden > 0 && at < rows.len() {
            *rows.last_mut().unwrap() =
                message(&format!("↓ {} more", layout.hidden), cols, palette);
        }
        rows
    }
}

/// Equality is used only for caret navigation. Never use this key to skip
/// matching, submit a command, or identify a catalog entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Navigation(u64);

impl Navigation {
    pub fn new(text: &str) -> Self {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        Self(hasher.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DARK: Palette = Palette {
        mode: super::super::theme::Mode::Dark,
    };
    #[test]
    fn a_one_row_window_spends_its_row_on_the_selection() {
        for budget in 0..=9 {
            let frame = Layout::new(20, 15, 0, budget);
            assert_eq!(frame.rows, budget);
            if budget > 0 {
                assert!((frame.window.start..frame.window.end).contains(&15));
            }
        }
    }

    #[test]
    fn dangerous_text_is_inert_and_tiny_frames_do_not_wrap() {
        for width in 0u16..=65 {
            let frame = Frame {
                title: "skills",
                tab: Some("공유"),
                selected: 0,
                layout: Layout::new(2, 0, 0, 5),
                empty: ["", ""],
                flex_description: true,
            };
            let rows = frame.paint(2, |_| ["메뉴", "\x1b[2J\nsecond", "한글"], width, DARK);
            assert_eq!(rows.len(), 5);
            for row in rows {
                assert!(!row.contains("\x1b[2J") && !row.contains('\n'));
                assert!(
                    cells(&row) <= usize::from(width.saturating_sub(1)),
                    "{width}: {row:?}"
                );
            }
        }
    }
}
