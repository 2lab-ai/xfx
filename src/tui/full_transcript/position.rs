//! Where the full transcript's reader is: upstream's
//! `transcript_presentation.State` (`vercel-labs/fx@481104fd
//! src/core/output/transcript_presentation.zig:52-305`), the parts the screen
//! uses.
//!
//! The offset counts rows **from the top** of the page, and `follow_tail` says
//! the screen sits at its end. A page that rebuilds while the reader is not at
//! the end -- a call settled and its line lost a row, a request's line went in
//! above, the answer landed below -- would show other rows at the same
//! offset, so the position is pinned to the entry that holds it, and to how
//! far into that entry it is, and found there again on the rebuilt page
//! (026a8f4e, b1a53b01).
//!
//! **A width change is a rebuild like any other**: the page laid out at the
//! old width is the one the position is pinned on, and the page at the new
//! width the one it is found on. Upstream's `prepare_projection`
//! (`:115-122`), which would instead queue the bookmark the last selection
//! refreshed, is called only by `buildFullTranscriptProjection`
//! (`src/ui/transcript/runtime.zig:10661-10676@481104fd`), and only tests
//! call that -- `runtime.zig`'s own, `runtime_tests.zig`'s and
//! `src/ui/resize_tests.zig`'s; the screen's pages are installed
//! through `presentationForRebuiltPage` (`:11584-11590`), which pins.
//!
//! Left out: upstream's `anchor` (the entry an approval's transcript opens
//! at) and the depth and snapshot it keeps for the inline screen. xfx's screen
//! always opens at the tail and has nothing to anchor it elsewhere.

/// Where an entry starts on a page: the id it has, and its first row.
///
/// Ids rise in the order the entries were recorded, which is the page's but
/// for a request's line: it goes in above the calls its reply wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ItemRow {
    pub(super) id: usize,
    pub(super) row: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Reading {
    pub(super) scroll_rows: usize,
    pub(super) follow_tail: bool,
    pub(super) bookmark: Option<usize>,
    pub(super) bookmark_intra_row: usize,
    pub(super) bookmark_pending: bool,
}

impl Default for Reading {
    /// At the tail, as the screen opens (`State`'s defaults, `:52-61`).
    fn default() -> Self {
        Self {
            scroll_rows: 0,
            follow_tail: true,
            bookmark: None,
            bookmark_intra_row: 0,
            bookmark_pending: false,
        }
    }
}

impl Reading {
    /// `rows` up (toward the head) or down; the screen stops following
    /// (`scroll`, `:133-142`).
    pub(super) fn scroll(self, up: bool, rows: usize) -> Self {
        let mut next = self;
        next.follow_tail = false;
        next.bookmark_pending = false;
        next.scroll_rows = if up {
            next.scroll_rows.saturating_sub(rows)
        } else {
            next.scroll_rows.saturating_add(rows)
        };
        next
    }

    /// Pins the reading position to the entry it shows on the page
    /// `item_rows` measured, so the next selection keeps that entry in view
    /// (`pin_reading_position`, `:144-164`). Not while the screen follows the
    /// tail or a bookmark is already waiting.
    pub(super) fn pin_reading_position(self, item_rows: &[ItemRow]) -> Self {
        if self.follow_tail || self.bookmark_pending {
            return self;
        }
        let Some(item) = item_rows
            .iter()
            .take_while(|item| item.row <= self.scroll_rows)
            .last()
        else {
            return self;
        };
        let mut next = self;
        next.bookmark = Some(item.id);
        next.bookmark_intra_row = self.scroll_rows - item.row;
        next.bookmark_pending = true;
        next
    }

    /// The first row the screen shows on a page of `total_rows`, `visible_rows`
    /// of them at a time: a waiting bookmark's, the tail's when it follows,
    /// and otherwise the offset it had, kept on the page
    /// (`select_visual_offset`, `:166-202`, without the anchor).
    pub(super) fn select_visual_offset(
        self,
        total_rows: usize,
        visible_rows: usize,
        item_rows: &[ItemRow],
    ) -> (Self, usize) {
        let mut next = self;
        let max_offset = total_rows.saturating_sub(visible_rows);
        let offset = if next.bookmark_pending {
            next.bookmark_pending = false;
            next.follow_tail = false;
            match resolve_bookmark_row(item_rows, next.bookmark) {
                None => next.scroll_rows.min(max_offset),
                Some(item_row) => {
                    let item_end =
                        next_bookmark_item_row(item_rows, item_row).unwrap_or(total_rows);
                    let max_intra_row = item_end.saturating_sub(item_row).saturating_sub(1);
                    item_row
                        .saturating_add(next.bookmark_intra_row.min(max_intra_row))
                        .min(max_offset)
                }
            }
        } else if next.follow_tail {
            max_offset
        } else {
            next.scroll_rows.min(max_offset)
        };
        next.scroll_rows = offset;
        next.follow_tail = offset == max_offset;
        (next.refresh_bookmark(item_rows, offset), offset)
    }

    /// The entry at `offset` and how far into it (`refresh_bookmark`,
    /// `:254-275`).
    fn refresh_bookmark(self, item_rows: &[ItemRow], offset: usize) -> Self {
        let selected = item_rows
            .iter()
            .take_while(|item| item.row <= offset)
            .last()
            .or_else(|| item_rows.first());
        let Some(item) = selected else {
            return self;
        };
        let mut next = self;
        next.bookmark = Some(item.id);
        next.bookmark_intra_row = offset.saturating_sub(item.row);
        next
    }
}

/// The row of entry `id`, or of the nearest entry before it, or after it, when
/// it is not on the page (`resolve_bookmark_row`, `:278-298`).
fn resolve_bookmark_row(item_rows: &[ItemRow], id: Option<usize>) -> Option<usize> {
    let target = id?;
    let mut preceding: Option<ItemRow> = None;
    let mut following: Option<ItemRow> = None;
    for item in item_rows {
        if item.id == target {
            return Some(item.row);
        }
        if item.id < target {
            if preceding.is_none_or(|kept| item.id > kept.id) {
                preceding = Some(*item);
            }
        } else if following.is_none_or(|kept| item.id < kept.id) {
            following = Some(*item);
        }
    }
    preceding.or(following).map(|item| item.row)
}

/// The first row below `current_row` where an entry starts
/// (`next_bookmark_item_row`, `:300-305`).
fn next_bookmark_item_row(item_rows: &[ItemRow], current_row: usize) -> Option<usize> {
    item_rows
        .iter()
        .find(|item| item.row > current_row)
        .map(|item| item.row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(rows: &[(usize, usize)]) -> Vec<ItemRow> {
        rows.iter().map(|&(id, row)| ItemRow { id, row }).collect()
    }

    fn reading(scroll_rows: usize) -> Reading {
        Reading {
            scroll_rows,
            follow_tail: false,
            ..Reading::default()
        }
    }

    #[test]
    fn scrolling_saturates_and_leaves_the_tail() {
        // `transcript_presentation.zig:331-340@481104fd`.
        let at_start = Reading {
            scroll_rows: 1,
            ..Reading::default()
        }
        .scroll(true, 3);
        assert_eq!(at_start.scroll_rows, 0);
        assert!(!at_start.follow_tail);
        let at_end = reading(usize::MAX - 1).scroll(false, 3);
        assert_eq!(at_end.scroll_rows, usize::MAX);
    }

    #[test]
    fn a_bookmark_is_clamped_to_its_entry_and_a_missing_one_takes_its_neighbour() {
        // `transcript_presentation.zig:363-395@481104fd`.
        let item_rows = items(&[(10, 1), (30, 8)]);
        let clamped = Reading {
            bookmark: Some(10),
            bookmark_intra_row: 99,
            bookmark_pending: true,
            ..reading(4)
        }
        .select_visual_offset(14, 4, &item_rows);
        assert_eq!(clamped.1, 7);

        let neighbor = Reading {
            bookmark: Some(20),
            bookmark_pending: true,
            ..reading(4)
        }
        .select_visual_offset(14, 4, &item_rows);
        assert_eq!(neighbor.1, 1);
        assert_eq!(neighbor.0.bookmark, Some(10));

        let following = Reading {
            bookmark: Some(5),
            bookmark_intra_row: 1,
            bookmark_pending: true,
            ..reading(4)
        }
        .select_visual_offset(14, 4, &item_rows);
        assert_eq!(following.1, 2);
        assert_eq!(following.0.bookmark, Some(10));
    }

    #[test]
    fn the_reading_position_is_pinned_to_its_entry_for_a_rebuilt_page() {
        // `transcript_presentation.zig:397-448@481104fd`, case by case.
        let outgoing = items(&[(1, 0), (2, 2), (3, 5)]);
        // Entry 2 grew by four rows on the rebuilt page.
        let rebuilt = items(&[(1, 0), (2, 2), (3, 9)]);
        // Row 6 is one row into entry 3 on the outgoing page.
        let reading6 = reading(6);
        assert_eq!(reading6.select_visual_offset(20, 4, &rebuilt).1, 6);
        assert_eq!(
            reading6
                .pin_reading_position(&outgoing)
                .select_visual_offset(20, 4, &rebuilt)
                .1,
            10
        );

        let following_tail = Reading::default();
        assert_eq!(
            following_tail,
            following_tail.pin_reading_position(&outgoing)
        );
        let queued = Reading {
            bookmark: Some(2),
            bookmark_pending: true,
            ..reading(0)
        };
        assert_eq!(queued, queued.pin_reading_position(&outgoing));
        // Upstream's third case, a pending anchor (`:426-432`), has no
        // counterpart: this screen has no anchor.
        assert_eq!(reading6, reading6.pin_reading_position(&[]));
    }

    #[test]
    fn a_width_change_pins_on_the_old_page_and_finds_the_entry_on_the_new() {
        // The page laid out narrower puts the entry lower; the position is
        // pinned on the page it was read on and found on the new one.
        let wide = items(&[(1, 0), (2, 2), (3, 5)]);
        let narrow = items(&[(1, 0), (2, 3), (3, 9)]);
        let (read, offset) = reading(6).select_visual_offset(20, 4, &wide);
        assert_eq!(offset, 6);
        let (moved, offset) = read
            .pin_reading_position(&wide)
            .select_visual_offset(30, 4, &narrow);
        assert_eq!(offset, 10);
        assert!(!moved.follow_tail);
        // The tail is followed across one, and nothing is pinned.
        let (tail, offset) = Reading::default().select_visual_offset(20, 4, &wide);
        assert!(tail.follow_tail);
        assert_eq!(offset, 16);
        let (tail, offset) = tail
            .pin_reading_position(&wide)
            .select_visual_offset(30, 4, &narrow);
        assert!(tail.follow_tail && !tail.bookmark_pending);
        assert_eq!(offset, 26);
    }

    #[test]
    fn an_empty_page_is_followed_from_row_zero() {
        // `select_visual_offset` on nothing: no rows, no entries.
        let (read, offset) = Reading::default().select_visual_offset(0, 36, &[]);
        assert_eq!(offset, 0);
        assert!(read.follow_tail);
        assert_eq!(read.bookmark, None);
        // A reader scrolled up on a page that is now empty is at its end.
        let (read, offset) = reading(9)
            .pin_reading_position(&[])
            .select_visual_offset(0, 36, &[]);
        assert_eq!(offset, 0);
        assert!(read.follow_tail);
    }

    #[test]
    fn back_at_the_tail_the_reader_follows_what_is_added() {
        // Up a page, down past the end: the selection that lands on the last
        // offset follows again, so the rows added next are scrolled into.
        let page = items(&[(1, 0), (2, 10), (3, 30)]);
        let (read, offset) = Reading::default().select_visual_offset(50, 10, &page);
        assert_eq!(offset, 40);
        let (read, offset) = read.scroll(true, 10).select_visual_offset(50, 10, &page);
        assert_eq!((offset, read.follow_tail), (30, false));
        let (read, offset) = read.scroll(false, 25).select_visual_offset(50, 10, &page);
        assert_eq!((offset, read.follow_tail), (40, true));
        let grown = items(&[(1, 0), (2, 10), (3, 30), (4, 50)]);
        let (read, offset) = read
            .pin_reading_position(&page)
            .select_visual_offset(60, 10, &grown);
        assert_eq!((offset, read.follow_tail), (50, true));
    }
}
