//! The document's newest lines, kept so that a screen of another size can be
//! given them again at its own width.
//!
//! A terminal that changes size keeps the rows it has: it cuts them, or runs
//! each one on over the next, and none of that is how the document would lie on
//! the new screen. Upstream writes its whole document again, over an erased
//! screen and an erased scrollback (`requestTerminalResetAfterResize`,
//! `transcript/runtime.zig:11229@v0.0.21`). xfx never erases a scrollback, so
//! it writes again what the screen shows and leaves what scrolled off alone --
//! and for that it needs the lines rather than the rows.
//!
//! What is kept is what the terminal was given, operation by operation
//! ([`Op`]). Rows that were laid out for one width before they were queued -- a
//! table, a code panel, a tool group -- come with how they are laid out for
//! another ([`Layout`]).

use std::collections::VecDeque;
use std::rc::Rc;

use super::super::theme::{DocumentRow, Mode, Palette, Redraw};
use super::super::wrap;
use super::{ellipsized, inner, recoloured, texts, Gutter, Op, Role, Roles};

/// How many rows are kept: several of the tallest screens, so that one that
/// grows much wider, on which the same lines take fewer rows, is still filled.
const KEPT_ROWS: usize = 2048;

/// What a layout is made for.
#[derive(Clone, Copy)]
pub(crate) struct View {
    pub(crate) cols: u16,
    pub(crate) palette: Palette,
    /// Whether a tool group is its header alone.
    pub(crate) collapsed: bool,
}

/// How rows that are laid out before they are queued are laid out again.
pub(crate) type Layout = Rc<dyn Fn(View) -> Vec<Laid>>;

/// One row a [`Layout`] makes: its text, what it is, and how its writer draws
/// it in either mode when it does.
#[derive(Clone)]
pub(crate) struct Laid {
    pub(crate) text: String,
    pub(crate) kind: DocumentRow,
    pub(crate) redraw: Option<Redraw>,
}

/// One row of the document on a screen of one width, and where it is from: row
/// `at` of the `of` that part `part` takes there.
pub(crate) struct Row {
    pub(crate) laid: Laid,
    part: usize,
    at: usize,
    of: usize,
}

#[derive(Clone)]
enum Body {
    Text(String, Roles),
    /// The open block's rows, as [`Op::Block`] has them.
    Block(Vec<String>, Vec<DocumentRow>, Vec<Option<Redraw>>),
}

#[derive(Clone)]
struct Line {
    body: Body,
    gutter: Gutter,
    kind: DocumentRow,
    /// The mode its own colours are spelled in.
    painted: Mode,
}

/// A line, or every line of one [`Layout`].
#[derive(Clone)]
struct Part {
    layout: Option<Layout>,
    lines: Vec<Line>,
    /// About how many rows it takes.
    rows: usize,
}

/// See the module.
#[derive(Clone)]
pub(super) struct Written {
    parts: VecDeque<Part>,
    /// How many parts are no longer kept.
    dropped: usize,
    rows: usize,
    open: Option<Line>,
    gutter: Gutter,
    kind: DocumentRow,
    /// The layout whose lines are being written, and whether one was.
    layout: Option<(Layout, bool)>,
    /// The part a half answer that may be taken back starts at.
    anchor: Option<usize>,
}

/// What the document's open line is once everything given has been taken.
pub(super) struct Open {
    pub(super) text: String,
    pub(super) roles: Roles,
    pub(super) rows: usize,
    pub(super) block: bool,
    pub(super) gutter: Gutter,
    pub(super) kind: DocumentRow,
}

impl Written {
    pub(super) fn new() -> Self {
        Self {
            parts: VecDeque::new(),
            dropped: 0,
            rows: 0,
            open: None,
            gutter: Gutter::None,
            kind: DocumentRow::Plain,
            layout: None,
            anchor: None,
        }
    }

    /// Takes one operation the terminal took, on a screen `cols` wide.
    ///
    /// `kept` is whether the rows an [`Op::TakeBack`] was for stayed
    /// ([`super::Transcript::kept`]).
    pub(super) fn take(&mut self, op: Op, cols: u16, mode: Mode, kept: bool) {
        match op {
            Op::Push(text, role) => {
                let mut roles = Roles::default();
                roles.extend(text.len(), role);
                self.text(&text, &roles, cols, mode);
            }
            Op::Runs(text, roles) => self.text(&text, &roles, cols, mode),
            Op::EndLine => {
                if self.open.is_none() {
                    self.begin(mode);
                }
                self.finish(cols);
            }
            Op::Gutter(gutter) => self.gutter = gutter,
            Op::Kind(kind) => self.kind = kind,
            Op::Block(rows, kinds, redraws, painted) => {
                self.open = Some(Line {
                    body: Body::Block(rows, kinds, redraws),
                    gutter: self.gutter,
                    kind: self.kind,
                    painted,
                });
            }
            Op::Layout(layout) => self.layout = layout.map(|layout| (layout, false)),
            Op::Anchor => self.anchor = Some(self.dropped + self.parts.len()),
            Op::TakeBack if kept => {}
            Op::TakeBack => {
                let from = self.anchor.unwrap_or(usize::MAX);
                while self.dropped + self.parts.len() > from {
                    let Some(part) = self.parts.pop_back() else {
                        break;
                    };
                    self.rows -= part.rows;
                }
            }
            Op::IfKept(_) if !kept => {}
            Op::IfKept(line) => {
                let mut roles = Roles::default();
                roles.extend(line.len(), Role::Plain);
                for (text, roles) in [(line, roles), (String::new(), Roles::default())] {
                    self.open = Some(Line {
                        body: Body::Text(text, roles),
                        gutter: Gutter::Indent,
                        kind: self.kind,
                        painted: mode,
                    });
                    self.finish(cols);
                }
            }
        }
    }

    fn text(&mut self, text: &str, roles: &Roles, cols: u16, mode: Mode) {
        let mut at = 0;
        for (index, segment) in text.split('\n').enumerate() {
            if index > 0 {
                self.finish(cols);
            }
            if self.open.is_none() {
                self.begin(mode);
            }
            if let Some(Line {
                body: Body::Text(open, spans),
                ..
            }) = &mut self.open
            {
                open.push_str(segment);
                spans.extend_from(roles, at..at + segment.len());
            }
            at += segment.len() + 1;
        }
    }

    fn begin(&mut self, painted: Mode) {
        self.open = Some(Line {
            body: Body::Text(String::new(), Roles::default()),
            gutter: self.gutter,
            kind: self.kind,
            painted,
        });
    }

    fn finish(&mut self, cols: u16) {
        let Some(line) = self.open.take() else {
            return;
        };
        let rows = match &line.body {
            Body::Text(text, _) => {
                self.gutter = self.gutter.continued();
                text.len() / usize::from(cols.max(1)) + 1
            }
            Body::Block(rows, ..) => rows.len(),
        };
        self.rows += rows;
        match (&mut self.layout, self.parts.back_mut()) {
            (Some((_, true)), Some(part)) => {
                part.lines.push(line);
                part.rows += rows;
            }
            (layout, _) => {
                let layout = layout.as_mut().map(|(layout, begun)| {
                    *begun = true;
                    Rc::clone(layout)
                });
                self.parts.push_back(Part {
                    layout,
                    lines: vec![line],
                    rows,
                });
            }
        }
        while let Some(part) = self
            .parts
            .front()
            .filter(|part| self.parts.len() > 1 && self.rows - part.rows >= KEPT_ROWS)
        {
            self.rows -= part.rows;
            self.dropped += 1;
            self.parts.pop_front();
        }
    }

    /// Whether every line the document was given is still kept.
    pub(super) fn whole(&self) -> bool {
        self.dropped == 0
    }

    /// The open line or block, as the next write finds it.
    pub(super) fn open_line(&self, view: View) -> Open {
        let closed = Open {
            text: String::new(),
            roles: Roles::default(),
            rows: 0,
            block: false,
            gutter: self.gutter,
            kind: self.kind,
        };
        match &self.open {
            None => closed,
            Some(line) => {
                let rows = line.rows(view).len();
                match &line.body {
                    Body::Text(text, roles) => Open {
                        text: text.clone(),
                        roles: roles.clone(),
                        rows,
                        gutter: line.gutter,
                        ..closed
                    },
                    Body::Block(..) => Open {
                        rows,
                        block: true,
                        ..closed
                    },
                }
            }
        }
    }

    /// Every kept row, as it lies on a screen for `view`.
    pub(super) fn rows(&self, view: View) -> Vec<Row> {
        let mut rows = Vec::new();
        let parts = self.parts.iter().map(|part| part.rows(view));
        let open = self.open.iter().map(|line| line.rows(view));
        for (part, laid) in (self.dropped..).zip(parts.chain(open)) {
            let of = laid.len();
            rows.extend(
                laid.into_iter()
                    .enumerate()
                    .map(|(at, laid)| Row { laid, part, at, of }),
            );
        }
        rows
    }

    /// How many of `rows`, this document's at `view`, are of what came since
    /// the anchor; `None` when nothing says.
    pub(super) fn since_anchor(&self, rows: &[Row]) -> Option<usize> {
        let anchor = self.anchor.filter(|part| *part >= self.dropped)?;
        Some(rows.iter().filter(|row| row.part >= anchor).count())
    }

    /// Where in `after` -- this document's rows, and what it was given since,
    /// at `to` -- the row `index` of `before`, its rows at `from`, begins.
    /// `before.len()` asks for the first thing `before` does not hold.
    ///
    /// Never past it. A line is found by its text; a table's or a group's row
    /// by its number, from whichever end puts it earlier, because a wider
    /// screen joins such rows and a narrower one cuts them.
    pub(super) fn find(
        &self,
        before: &[Row],
        index: usize,
        after: &[Row],
        from: View,
        to: View,
    ) -> usize {
        let Some(row) = before.get(index).or(before.last()) else {
            return 0;
        };
        let past = index >= before.len();
        let at = row.at + usize::from(past);
        let open = row.part == self.dropped + self.parts.len();
        let first = after.partition_point(|other| other.part < row.part);
        let of = after[first..]
            .iter()
            .take_while(|other| other.part == row.part)
            .count();
        if past && !open {
            return first + of;
        }
        let line = if open {
            self.open.as_ref()
        } else {
            self.parts
                .get(row.part - self.dropped)
                .filter(|part| part.layout.is_none())
                .and_then(|part| part.lines.first())
        };
        let at = match line {
            Some(Line {
                body: Body::Text(text, _),
                gutter,
                ..
            }) => {
                let starts = |view: View| -> Vec<usize> {
                    gutter
                        .wrap(text, inner(view.cols, *gutter))
                        .iter()
                        .map(|row| row.row.start)
                        .collect()
                };
                let start = starts(from).get(at).copied().unwrap_or(text.len());
                starts(to)
                    .partition_point(|other| *other <= start)
                    .saturating_sub(1)
            }
            _ => at.min(of.saturating_sub(row.of - at)),
        };
        first + at.min(of)
    }
}

impl Part {
    fn rows(&self, view: View) -> Vec<Laid> {
        match &self.layout {
            None => self.lines.iter().flat_map(|line| line.rows(view)).collect(),
            Some(layout) => layout(view)
                .into_iter()
                .flat_map(|laid| laid.fitted(view))
                .collect(),
        }
    }
}

impl Laid {
    pub(crate) fn plain(text: &str, kind: DocumentRow) -> Self {
        Self {
            text: text.to_string(),
            kind,
            redraw: None,
        }
    }

    /// The row cut to the screen as a block's is, or run on over the rows
    /// under it as a line's is.
    fn fitted(self, view: View) -> Vec<Laid> {
        if let Some(redraw) = &self.redraw {
            return vec![Self::drawn(redraw, self.kind, view)];
        }
        let kind = self.kind;
        texts(
            &self.text,
            &Roles::default(),
            view.cols,
            Gutter::None,
            view.palette,
        )
        .iter()
        .map(|text| Self::plain(text, kind))
        .collect()
    }

    fn drawn(redraw: &Redraw, kind: DocumentRow, view: View) -> Laid {
        Laid {
            text: ellipsized(redraw.drawn(view.palette.mode), view.cols),
            kind,
            redraw: Some(redraw.map(|row| ellipsized(row, view.cols))),
        }
    }
}

impl Line {
    fn rows(&self, view: View) -> Vec<Laid> {
        let palette = view.palette;
        let painted = |text: String, kind: DocumentRow| {
            if self.painted == palette.mode {
                text
            } else {
                recoloured(&text, kind, palette)
            }
        };
        match &self.body {
            Body::Text(text, roles) => texts(text, roles, view.cols, self.gutter, palette)
                .into_iter()
                .map(|text| Laid {
                    text: painted(text, self.kind),
                    kind: self.kind,
                    redraw: None,
                })
                .collect(),
            Body::Block(rows, kinds, redraws) => rows
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    let kind = kinds.get(index).copied().unwrap_or_default();
                    match redraws.get(index).and_then(Option::as_ref) {
                        Some(redraw) => Laid::drawn(redraw, kind, view),
                        None => Laid {
                            text: ellipsized(&painted(row.clone(), kind), view.cols),
                            kind,
                            redraw: None,
                        },
                    }
                })
                .collect(),
        }
    }
}

/// How many rows a row of this text takes on a terminal `cols` wide that runs
/// a row that is too long on over the next.
pub(crate) fn run_on(text: &str, cols: u16) -> usize {
    usize::from(wrap::width(text))
        .div_ceil(usize::from(cols.max(1)))
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::super::{Held, Landed, Transcript};
    use super::*;

    const DARK: Palette = Palette { mode: Mode::Dark };
    const LIGHT: Palette = Palette { mode: Mode::Light };

    fn view(cols: u16) -> View {
        View {
            cols,
            palette: DARK,
            collapsed: false,
        }
    }

    /// Writes what is queued, and gives the rows as they lie over one another.
    fn land(transcript: &mut Transcript, rows: &mut Vec<String>) {
        while transcript
            .emit_front(DARK, |append| {
                let settled = append.rows.len() - append.scroll;
                rows.truncate(rows.len() - settled);
                rows.extend(append.rows.iter().cloned());
                rows.truncate(rows.len() - append.release);
                Landed::<()>::All
            })
            .is_some()
        {}
    }

    /// Everything a document is given, `step` characters of its text at a time,
    /// ending inside a line.
    fn give(transcript: &mut Transcript, step: usize) {
        let words = |transcript: &mut Transcript, text: &str| {
            let text: Vec<char> = text.chars().collect();
            for piece in text.chunks(step) {
                transcript.queue_push(&piece.iter().collect::<String>(), Role::Plain);
            }
        };
        transcript.queue_gutter(Gutter::Rail);
        words(
            transcript,
            "what was asked, on a line that is longer than the screen\n\nand another",
        );
        transcript.queue_end_line();
        transcript.queue_gutter(Gutter::None);
        transcript.queue_end_line();
        // An answer's line is whole when it is given.
        transcript.queue_gutter(Gutter::Indent);
        transcript.queue_push(
            "- an item with a tail that wraps under its text and goes on and on\n",
            Role::Plain,
        );
        transcript.queue_end_line();
        let rule: Layout = Rc::new(|view| {
            let row = "-".repeat(usize::from(view.cols));
            vec![Laid::plain(&row, DocumentRow::Plain); 2]
        });
        transcript.queue_gutter(Gutter::None);
        transcript.queue_layout(Some(Rc::clone(&rule)));
        for row in rule(view(transcript.cols)) {
            transcript.queue_push(&row.text, Role::Plain);
            transcript.queue_end_line();
        }
        transcript.queue_layout(None);
        transcript.queue_gutter(Gutter::Head(super::super::Tone::Warning));
        transcript.queue_push_runs(&[
            ("a topic:", Role::Label(super::super::Tone::Warning)),
            (
                " and what is said of it, which wraps\nas well",
                Role::Notice,
            ),
        ]);
        transcript.queue_end_line();
        transcript.queue_gutter(Gutter::None);
        let block = |rows: &[&str]| rows.iter().map(ToString::to_string).collect::<Vec<_>>();
        for rows in [block(&["one"]), block(&["one", &"two ".repeat(20), ""])] {
            transcript.queue_block(rows, Vec::new(), Vec::new(), Mode::Dark);
        }
        transcript.queue_end_line();
        transcript.queue_gutter(Gutter::Rail);
        words(transcript, "the last line has not ended and is not short");
    }

    #[test]
    fn a_document_laid_out_again_is_the_one_a_screen_of_that_size_was_given() {
        for from in [20, 33, 80] {
            for to in [11, 20, 34, 120] {
                for step in [1, 7, 500] {
                    let (mut wanted, mut rows) = (Vec::new(), Vec::new());
                    let mut fresh = Transcript::new(to);
                    give(&mut fresh, step);
                    land(&mut fresh, &mut wanted);

                    let mut transcript = Transcript::new(from);
                    give(&mut transcript, step);
                    land(&mut transcript, &mut rows);
                    transcript.resize_unfinished(to);
                    transcript.stage();
                    let held = Held::Written {
                        rows: rows.len(),
                        grown: 0,
                    };
                    let mut again = transcript.lay_again(held, view(from), view(to), 0).append;
                    transcript.settle();
                    assert_eq!(again.rows, wanted, "{from} to {to}, {step}");
                    // And what is written next goes on from there.
                    for after in [&mut transcript, &mut fresh] {
                        after.queue_push(" but goes on", Role::Plain);
                    }
                    land(&mut transcript, &mut again.rows);
                    land(&mut fresh, &mut wanted);
                    assert_eq!(again.rows, wanted, "{from} to {to}, {step}");
                }
            }
        }
    }

    #[test]
    fn only_what_the_screen_still_had_is_written_again_and_none_of_it_is_short() {
        // For every number of rows a terminal can have kept: the first row
        // written again is in the line the first of them is in, or before it,
        // and says no less than it did.
        for (from, to) in [(33, 20), (20, 33), (80, 50), (50, 79)] {
            let mut rows = Vec::new();
            let mut transcript = Transcript::new(from);
            give(&mut transcript, 500);
            land(&mut transcript, &mut rows);
            let letters = |rows: &[String]| -> String {
                let bare = super::super::super::full_transcript::unpainted(&rows.concat());
                bare.chars().filter(|c| c.is_alphabetic()).collect()
            };
            transcript.resize_unfinished(to);
            let whole = transcript.written.rows(view(to)).len();
            for kept in 0..=rows.len() {
                transcript.stage();
                let held = Held::Written {
                    rows: kept,
                    grown: 0,
                };
                let again = transcript.lay_again(held, view(from), view(to), 0).append;
                transcript.unstage();
                let (had, has) = (letters(&rows[rows.len() - kept..]), letters(&again.rows));
                // A row of the block is cut where the screen ends.
                let cut = "two".len() * 20;
                assert!(has.len() + cut >= had.len(), "{from} to {to}, {kept}");
                if kept < 3 {
                    assert!(has.ends_with(&had), "{from} to {to}, {kept}: {has} / {had}");
                }
                if kept == rows.len() {
                    assert_eq!(again.rows.len(), whole);
                }
            }
        }
    }

    #[test]
    fn what_a_terminal_kept_is_counted_in_its_own_rows() {
        let mut transcript = Transcript::new(40);
        let mut rows = Vec::new();
        for n in 0..6 {
            transcript.queue_push(&format!("{n}{}", "x".repeat(29)), Role::Plain);
            transcript.queue_end_line();
        }
        land(&mut transcript, &mut rows);
        assert_eq!(rows.len(), 6);
        transcript.resize_unfinished(20);
        let mut kept = |held| {
            transcript.stage();
            let again = transcript.lay_again(held, view(40), view(20), 0);
            transcript.unstage();
            (again.append.rows.len(), again.foreign)
        };
        // Each row of thirty is two of twenty.
        assert_eq!(kept(Held::Measured(4)), (4, 0));
        assert_eq!(kept(Held::Measured(3)), (4, 0), "half a line is a line");
        assert_eq!(kept(Held::Measured(0)), (0, 0));
        // More than the document has is what was there before it.
        assert_eq!(kept(Held::Measured(15)), (12, 3));
        assert_eq!(kept(Held::Written { rows: 6, grown: 5 }), (12, 5));
        assert_eq!(kept(Held::Written { rows: 5, grown: 5 }), (10, 0));
    }

    #[test]
    fn the_lines_kept_are_bounded_and_the_newest() {
        let mut transcript = Transcript::new(20);
        for n in 0..3 * KEPT_ROWS {
            transcript.queue_push(&format!("line {n}"), Role::Plain);
            transcript.queue_end_line();
            land(&mut transcript, &mut Vec::new());
        }
        let rows = transcript.written.rows(view(20));
        assert!((KEPT_ROWS..KEPT_ROWS + 2).contains(&rows.len()));
        assert_eq!(
            rows.last().map(|row| row.laid.text.as_str()),
            Some(&*format!("line {}", 3 * KEPT_ROWS - 1))
        );
        assert!(!transcript.written.whole());
    }

    #[test]
    fn a_row_is_laid_out_again_in_the_colours_of_now() {
        let mut transcript = Transcript::new(20);
        let grey = |palette: Palette| format!("{}quiet{}", palette.dim(), palette.reset());
        transcript.queue_push(&grey(DARK), Role::Plain);
        transcript.queue_end_line();
        land(&mut transcript, &mut Vec::new());
        let light = View {
            palette: LIGHT,
            ..view(20)
        };
        let rows = transcript.written.rows(light);
        assert_eq!(rows[0].laid.text, grey(LIGHT));
    }

    #[test]
    fn a_half_answer_that_was_taken_back_is_not_written_again() {
        let mut transcript = Transcript::new(20);
        let mut rows = Vec::new();
        transcript.queue_push("before", Role::Plain);
        transcript.queue_end_line();
        transcript.queue_end_line();
        transcript.queue_anchor();
        transcript.queue_push("half an ans", Role::Plain);
        transcript.queue_take_back("started again".to_string());
        transcript.queue_push("the answer", Role::Plain);
        land(&mut transcript, &mut rows);
        let texts: Vec<String> = transcript
            .written
            .rows(view(20))
            .into_iter()
            .map(|row| row.laid.text)
            .collect();
        assert_eq!(texts, ["before", "", "the answer"]);
    }
}
