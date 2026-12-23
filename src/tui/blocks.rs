//! The assistant blocks the transcript lays out whole: a finished table, a
//! fenced code block, and a thematic rule (`transcript_blocks.zig` and
//! `assistant_wrap.zig` at vercel-labs/fx `c1db9191`; a table is laid out as
//! v0.0.21 does, `1790ba8e6`).
//!
//! The markdown presenter holds these three back until they are complete and
//! hands them over as payloads ([`crate::markdown::Event`]); this module is
//! what upstream's transcript does with them. A table and a code block render
//! at the screen less the assistant gutter, and then every row that shows
//! something is pushed right by that gutter ([`table_row_bytes`],
//! [`code_block_row_bytes`], the call shape at `transcript_blocks.zig:1912-1930`).
//! A thematic rule draws its own gutter ([`render_thematic_rule`]).
//!
//! The bytes are upstream's, byte for byte. Where Zig would trip a safety
//! check on a malformed payload (a ragged alignment list) this port reads past
//! it instead, because a paint path must not panic; a payload the presenter
//! produces never reaches those branches.
//!
//! Two carriers of SGR state live here, and neither is
//! [`super::pacer::SgrState`]. A code row carries only a foreground
//! ([`CodeStyle`], as upstream does). A table cell carries upstream's
//! `assistant_pacer.SgrState` ([`CellSgr`]): five attributes and a
//! foreground, re-opened in a fixed order. The pacer's own tracker models nine
//! slots, background included, and replays them in the order they were
//! opened, so reusing it would re-open what upstream drops, in another order.

#![cfg_attr(not(test), allow(dead_code))]

use std::borrow::Cow;

use super::theme::Slot;
use crate::markdown::code_highlight::{self, Variant};
use crate::markdown::code_highlight_languages as languages;
use crate::markdown::display_width as dw;
use crate::markdown::theme::{closing_for, sgr_has_param, Theme};
use crate::markdown::{
    write_table_header_cell, CodeBlockPayload, TableColumnAlign, TablePayload,
    TABLE_CELL_LINE_BREAK,
};

const ESC: u8 = 0x1b;
const DIM_OPEN: &[u8] = b"\x1b[2m";
const DIM_CLOSE: &[u8] = b"\x1b[22m";
const RESET: &[u8] = b"\x1b[0m";
const RULE: &[u8] = "\u{2500}".as_bytes();

// ---------------------------------------------------------------------------
// Gutter (`assistant_wrap.zig:386-407,790-805`)
// ---------------------------------------------------------------------------

/// How many columns the assistant's rows are indented by at `cols`
/// (`assistant_wrap.zig:386-388`).
pub(crate) fn gutter_width(cols: u16) -> u16 {
    if cols >= 3 {
        2
    } else if cols == 2 {
        1
    } else {
        0
    }
}

/// Indents every row of `bytes` that shows something by `gutter` spaces
/// (`assistant_wrap.zig:390-407`). A blank row, and a row that opens with a
/// control byte before anything visible, stays where it is.
pub(crate) fn prefix_structural_rows(bytes: &str, gutter: u16) -> String {
    if gutter == 0 || bytes.is_empty() {
        return bytes.to_owned();
    }
    let raw = bytes.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 8);
    let mut line_start = 0;
    while line_start < raw.len() {
        let newline = index_of_scalar_pos(raw, line_start, b'\n');
        let line_end = newline.unwrap_or(raw.len());
        if first_visible_width(&raw[line_start..line_end]).is_some() {
            out.extend(std::iter::repeat_n(' ', usize::from(gutter)));
        }
        // Both ends sit on a line feed or the end of the text, so the slice
        // is on character boundaries.
        out.push_str(&bytes[line_start..line_end]);
        if newline.is_some() {
            out.push('\n');
        }
        line_start = line_end + 1;
    }
    out
}

/// The width of the first visible unit of `text`, or `None` when a control
/// byte or the end comes first (`assistant_wrap.zig:790-805`).
fn first_visible_width(text: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < text.len() {
        if text[i] == ESC {
            let end = dw::ansi_sequence_end(text, i);
            if end <= i {
                return None;
            }
            i = end;
            continue;
        }
        if text[i] < 32 {
            return None;
        }
        let unit = dw::display_unit_at(text, i);
        if unit.cell_width > 0 {
            return Some(unit.cell_width);
        }
        i += unit.byte_len;
    }
    None
}

// ---------------------------------------------------------------------------
// Transcript call shapes (`transcript_blocks.zig:1912-1930`)
// ---------------------------------------------------------------------------

/// A completed table as transcript rows at `cols`: rendered at the screen
/// less the gutter, then indented by it.
pub(crate) fn table_row_bytes(table: &TablePayload, cols: u16) -> String {
    let gutter = gutter_width(cols);
    let rendered = render_table(table, cols.saturating_sub(gutter), Slot::Rule.tag());
    prefix_structural_rows(&rendered, gutter)
}

/// A completed code block as transcript rows at `cols`: rendered at the
/// screen less the gutter, then indented by it.
pub(crate) fn code_block_row_bytes(block: &CodeBlockPayload, cols: u16, theme: &Theme) -> String {
    let gutter = gutter_width(cols);
    let rendered = render_code_block(block, cols.saturating_sub(gutter), theme);
    prefix_structural_rows(&rendered, gutter)
}

// ---------------------------------------------------------------------------
// Thematic rule (`transcript_blocks.zig:444-457`)
// ---------------------------------------------------------------------------

/// A dim rule across the assistant's width, its gutter included and no line
/// feed after it; `colour` is a theme's for a rule, or nothing.
pub(crate) fn render_thematic_rule(cols: u16, colour: &str) -> String {
    if cols == 0 {
        return String::new();
    }
    let gutter = gutter_width(cols);
    let rule_width = cols.saturating_sub(gutter);
    let mut out = Vec::new();
    out.resize(usize::from(gutter), b' ');
    append_dim(&mut out, colour, |out| {
        append_rule(out, usize::from(rule_width));
    });
    into_string(out)
}

// ---------------------------------------------------------------------------
// Code block (`transcript_blocks.zig:1084-1370`)
// ---------------------------------------------------------------------------

/// A code block between two dim rules, the first naming its language
/// (`renderCodeBlockForTranscriptWithTheme`, `transcript_blocks.zig:1092-1147`).
///
/// The panel is as wide as the longest **source** line -- measured before
/// highlighting, so the colour escapes never widen it -- at least six cells
/// and at most `cols`. Long lines wrap inside it and keep their indent. At five
/// columns or fewer there is no panel, only the wrapped code.
///
/// `theme` picks the palette: its `light` flag is upstream's
/// `code_highlight_theme` variant, and its syntax slots are the active theme
/// upstream reads globally.
pub(crate) fn render_code_block(block: &CodeBlockPayload, cols: u16, theme: &Theme) -> String {
    if cols == 0 {
        return String::new();
    }
    let profile = if block.language.is_empty() {
        languages::infer(&block.code)
    } else {
        languages::resolve(&block.language)
    };
    let language: &str = if !block.language.is_empty() {
        &block.language
    } else {
        profile.map_or("", |inferred| inferred.label)
    };
    let variant = if theme.light {
        Variant::Light
    } else {
        Variant::Dark
    };
    let styled = profile.map(|resolved| {
        if resolved.diff_lines {
            code_highlight::highlight_diff(
                &block.code,
                variant,
                &theme.added_marker_open,
                &theme.removed_marker_open,
                theme,
            )
        } else {
            code_highlight::highlight(&block.code, resolved, variant, None, theme)
        }
    });
    let code = styled.as_deref().unwrap_or(&block.code).as_bytes();

    let max_code_width = max_code_line_width(block.code.as_bytes());
    let mut out = Vec::new();
    if cols <= 5 {
        render_unboxed_code(code, cols, &mut out);
        return into_string(out);
    }

    let panel_width = code_panel_width(max_code_width, language.as_bytes(), cols);
    if language.is_empty() {
        append_code_panel_rule(&mut out, panel_width, &theme.rule_open);
    } else {
        append_code_panel_header(&mut out, panel_width, language.as_bytes(), &theme.rule_open);
    }

    let mut start = 0;
    let mut emitted_line = false;
    while start < code.len() {
        let end = index_of_scalar_pos(code, start, b'\n').unwrap_or(code.len());
        append_code_panel_line(&mut out, &code[start..end], panel_width);
        emitted_line = true;
        if end == code.len() {
            break;
        }
        start = end + 1;
    }
    if !emitted_line {
        append_code_panel_line(&mut out, b"", panel_width);
    }
    append_code_panel_rule(&mut out, panel_width, &theme.rule_open);
    into_string(out)
}

/// The foreground a code row leaves open (`transcript_blocks.zig:1149-1176`).
///
/// Highlighting only ever colours the foreground, so that is all a wrapped
/// row has to re-open on the row after it.
#[derive(Debug, Clone, Copy, Default)]
struct CodeStyle<'a> {
    foreground: Option<&'a [u8]>,
}

impl<'a> CodeStyle<'a> {
    fn apply(&mut self, text: &'a [u8]) {
        let mut index = 0;
        while index < text.len() {
            if text[index] == ESC {
                let end = dw::ansi_sequence_end(text, index);
                if end > index {
                    self.apply_sequence(&text[index..end]);
                    index = end;
                    continue;
                }
            }
            index += dw::decode_next_rune(text, index).len;
        }
    }

    fn apply_sequence(&mut self, sequence: &'a [u8]) {
        if sequence.len() < 4
            || sequence[0] != ESC
            || sequence[1] != b'['
            || sequence[sequence.len() - 1] != b'm'
        {
            return;
        }
        // A CSI begins and ends on ASCII bytes, so a slice of valid text is
        // valid text.
        let Ok(text) = std::str::from_utf8(sequence) else {
            return;
        };
        if sgr_has_param(text, "38") {
            self.foreground = Some(sequence);
        } else if sequence == b"\x1b[39m" || sequence == RESET {
            self.foreground = None;
        }
    }
}

/// A display unit that takes at least one cell, located in its text.
#[derive(Debug, Clone, Copy)]
struct VisibleUnit {
    start: usize,
    len: usize,
    width: usize,
}

/// The first unit of `text` that takes a cell, escapes skipped
/// (`transcript_blocks.zig:1184-1199`).
fn first_code_glyph(text: &[u8]) -> Option<VisibleUnit> {
    let mut index = 0;
    while index < text.len() {
        if text[index] == ESC {
            let end = dw::ansi_sequence_end(text, index);
            if end > index {
                index = end;
                continue;
            }
        }
        let unit = dw::display_unit_at(text, index);
        if unit.cell_width > 0 {
            return Some(VisibleUnit {
                start: index,
                len: unit.byte_len,
                width: unit.cell_width,
            });
        }
        index += unit.byte_len;
    }
    None
}

/// The widest line of the raw source (`transcript_blocks.zig:1201-1211`).
fn max_code_line_width(code: &[u8]) -> usize {
    let mut max_width = 0;
    let mut start = 0;
    while start < code.len() {
        let end = index_of_scalar_pos(code, start, b'\n').unwrap_or(code.len());
        max_width = max_width.max(dw::visible_width(&code[start..end]));
        if end == code.len() {
            break;
        }
        start = end + 1;
    }
    max_width
}

/// `cols` is at least six here (`transcript_blocks.zig:1213-1219`).
fn code_panel_width(max_code_width: usize, language: &[u8], cols: u16) -> usize {
    let cols = usize::from(cols);
    let label_width = if language.is_empty() {
        0
    } else {
        dw::visible_width(language).min(cols - 4)
    };
    cols.min(6.max(max_code_width.max(label_width + 4)))
}

/// `─ label ───`, the label cut to fit (`transcript_blocks.zig:1221-1238`).
fn append_code_panel_header(out: &mut Vec<u8>, panel_width: usize, language: &[u8], colour: &str) {
    let label_limit = panel_width - 4;
    let label_prefix = dw::prefix_by_width(language, label_limit);
    let label: &[u8] = if label_prefix.is_empty() {
        b"?"
    } else {
        label_prefix
    };
    let label_width = dw::visible_width(label);

    append_dim(out, colour, |out| {
        out.extend_from_slice(RULE);
        out.push(b' ');
        out.extend_from_slice(label);
        out.push(b' ');
        append_rule(out, panel_width.saturating_sub(3 + label_width));
    });
    out.push(b'\n');
}

fn append_code_panel_rule(out: &mut Vec<u8>, panel_width: usize, colour: &str) {
    append_dim(out, colour, |out| append_rule(out, panel_width));
    out.push(b'\n');
}

/// What `write` writes, dim and in `colour`, a theme's or nothing: the TUI's
/// pen lifts the dim from under a colour (`super::theme::Pen`).
fn append_dim(out: &mut Vec<u8>, colour: &str, write: impl FnOnce(&mut Vec<u8>)) {
    out.extend_from_slice(DIM_OPEN);
    append_coloured(out, colour, write);
    out.extend_from_slice(DIM_CLOSE);
}

fn append_coloured(out: &mut Vec<u8>, colour: &str, write: impl FnOnce(&mut Vec<u8>)) {
    out.extend_from_slice(colour.as_bytes());
    write(out);
    if !colour.is_empty() {
        out.extend_from_slice(closing_for(colour).as_bytes());
    }
}

/// One source line, wrapped to the panel (`transcript_blocks.zig:1251-1292`).
///
/// A continuation row keeps the line's leading indent while that leaves room,
/// re-opens the foreground the previous row left open, and closes it again
/// before the row ends. A glyph wider than the room left becomes `?`.
fn append_code_panel_line(out: &mut Vec<u8>, line: &[u8], panel_width: usize) {
    let indent = leading_code_indent(line);
    let indent_width = dw::visible_width(indent);
    let mut remaining = line;
    let mut continuation = false;
    let mut style = CodeStyle::default();
    if remaining.is_empty() {
        out.push(b'\n');
        return;
    }
    while !remaining.is_empty() {
        let continuation_indent: &[u8] = if continuation && indent_width < panel_width {
            indent
        } else {
            b""
        };
        let available_width = panel_width - dw::visible_width(continuation_indent);
        let mut prefix = dw::prefix_by_width_ignoring_ansi(remaining, available_width);
        if first_code_glyph(prefix).is_none() {
            let Some(rune) = first_code_glyph(remaining) else {
                style.apply(remaining);
                break;
            };
            if rune.width > available_width {
                let mut fallback_style = style;
                fallback_style.apply(&remaining[..rune.start]);
                append_code_row(
                    out,
                    continuation_indent,
                    fallback_style,
                    b"?",
                    fallback_style,
                );
                style = fallback_style;
                remaining = &remaining[rune.start + rune.len..];
                continuation = true;
                continue;
            }
            prefix = &remaining[..rune.start + rune.len];
        }
        let row_style = style;
        style.apply(prefix);
        append_code_row(out, continuation_indent, row_style, prefix, style);
        remaining = &remaining[prefix.len()..];
        continuation = true;
    }
}

/// The run of spaces and tabs a line opens with
/// (`transcript_blocks.zig:1294-1298`).
fn leading_code_indent(line: &[u8]) -> &[u8] {
    let index = line
        .iter()
        .position(|&byte| byte != b' ' && byte != b'\t')
        .unwrap_or(line.len());
    &line[..index]
}

fn append_code_row(
    out: &mut Vec<u8>,
    leading: &[u8],
    before: CodeStyle<'_>,
    content: &[u8],
    after: CodeStyle<'_>,
) {
    out.extend_from_slice(leading);
    if let Some(foreground) = before.foreground {
        out.extend_from_slice(foreground);
    }
    out.extend_from_slice(content);
    if after.foreground.is_some() {
        out.extend_from_slice(RESET);
    }
    out.push(b'\n');
}

/// The code alone, wrapped to `cols`, for screens too narrow for a panel
/// (`transcript_blocks.zig:1315-1369`).
fn render_unboxed_code(code: &[u8], cols: u16, out: &mut Vec<u8>) {
    let cols = usize::from(cols);
    let mut start = 0;
    while start < code.len() {
        let end = index_of_scalar_pos(code, start, b'\n').unwrap_or(code.len());
        let line = &code[start..end];
        let indent = leading_code_indent(line);
        let indent_width = dw::visible_width(indent);
        let mut remaining = line;
        let mut continuation = false;
        let mut style = CodeStyle::default();
        if remaining.is_empty() {
            out.push(b'\n');
        }
        while !remaining.is_empty() {
            let continuation_indent: &[u8] = if continuation && indent_width < cols {
                indent
            } else {
                b""
            };
            let available_width = cols - dw::visible_width(continuation_indent);
            let mut prefix = dw::prefix_by_width_ignoring_ansi(remaining, available_width);
            if first_code_glyph(prefix).is_none() {
                let Some(rune) = first_code_glyph(remaining) else {
                    style.apply(remaining);
                    break;
                };
                if rune.width > available_width {
                    let mut fallback_style = style;
                    fallback_style.apply(&remaining[..rune.start]);
                    out.extend_from_slice(continuation_indent);
                    if let Some(foreground) = fallback_style.foreground {
                        out.extend_from_slice(foreground);
                    }
                    out.push(b'?');
                    if fallback_style.foreground.is_some() {
                        out.extend_from_slice(RESET);
                    }
                    style = fallback_style;
                    remaining = &remaining[rune.start + rune.len..];
                    out.push(b'\n');
                    continuation = true;
                    continue;
                }
                prefix = &remaining[..rune.start + rune.len];
            }
            let row_style = style;
            style.apply(prefix);
            out.extend_from_slice(continuation_indent);
            if let Some(foreground) = row_style.foreground {
                out.extend_from_slice(foreground);
            }
            out.extend_from_slice(prefix);
            if style.foreground.is_some() {
                out.extend_from_slice(RESET);
            }
            out.push(b'\n');
            remaining = &remaining[prefix.len()..];
            continuation = true;
        }
        if end == code.len() {
            break;
        }
        start = end + 1;
    }
}

// ---------------------------------------------------------------------------
// Table (`table_layout.zig`, `transcript_blocks.zig:1780-2956@1790ba8e6`)
// ---------------------------------------------------------------------------

/// A word up to this many cells is never cut: a column that cannot give one
/// that much changes the table's form instead. A longer one may break after
/// one of its marks, and only then anywhere.
const WHOLE_WORD_CELLS: usize = 16;

/// A column is at least this wide unless all of its text is narrower, so
/// every two-cell glyph fits it.
const MIN_COLUMN_CELLS: usize = 3;

/// A word at least this wide reads as a path, a URL or a hash.
const LONG_TOKEN_CELLS: usize = 20;

/// A long word may end a line after one of these.
const TOKEN_BREAK_MARKS: &[u8] = b"/-_,";

/// These end a word: none of them starts a line.
const CLOSING_PUNCTUATION: &[u8] = b",.;:)]}!?";

/// What stands between two columns that have no rule between them.
const BORDERLESS_GAP: &[u8] = b"  ";

/// How far a card's value sits in from its label.
const CARD_INDENT: usize = 2;

/// A table in the first form that keeps its words whole at `cols`: a boxed
/// grid, a grid without its frame, or a card a row. At two columns or fewer
/// each field is one cut line. `rule` is the colour of its rules, a theme's or
/// nothing.
pub(crate) fn render_table(table: &TablePayload, cols: u16, rule: &str) -> String {
    if table.column_count == 0 || table.rows.is_empty() {
        return String::new();
    }
    let table = &*with_tabs_as_spaces(table);
    let mut out = Vec::new();
    let cols = usize::from(cols);
    if cols <= 2 {
        render_cut_fields(table, cols, &mut out);
        return into_string(out);
    }
    let columns = measure_table_columns(table);
    match choose_table_layout(&columns, cols) {
        TableLayout::Boxed(widths) => render_boxed_grid(table, &widths, rule, &mut out),
        TableLayout::Borderless(widths) => render_borderless_grid(table, &widths, rule, &mut out),
        TableLayout::Cards => render_cards(table, cols, rule, &mut out),
    }
    into_string(out)
}

/// A tab takes no cell of the layout and moves the terminal's cursor, so in a
/// table it is a space.
fn with_tabs_as_spaces(table: &TablePayload) -> Cow<'_, TablePayload> {
    let has_tab = |cell: &String| cell.contains('\t');
    if !table.rows.iter().any(|row| row.cells.iter().any(has_tab)) {
        return Cow::Borrowed(table);
    }
    let mut table = table.clone();
    for cell in table.rows.iter_mut().flat_map(|row| &mut row.cells) {
        *cell = cell.replace('\t', " ");
    }
    Cow::Owned(table)
}

/// What a column's cells need, in cells of the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TableColumn {
    /// The widest line of a cell.
    natural: usize,
    /// The widest word.
    word: usize,
    /// The widest part of a word that has no break in it.
    piece: usize,
    /// The words of the body, and how many of them are long tokens.
    body_words: usize,
    long_words: usize,
}

impl TableColumn {
    fn add_cell(&mut self, cell: &[u8], in_body: bool) {
        for line in cell.split(|&byte| byte == TABLE_CELL_LINE_BREAK) {
            self.natural = self.natural.max(dw::visible_width_ignoring_ansi(line));
        }
        let mut word = 0;
        let mut piece = 0;
        let mut units = 0;
        // How wide the piece was at a mark; it ends there once something
        // that is not closing punctuation follows.
        let mut at_mark = None;
        let mut index = 0;
        loop {
            let byte = cell.get(index).copied();
            if matches!(byte, None | Some(b' ' | TABLE_CELL_LINE_BREAK)) {
                self.piece = self.piece.max(piece);
                self.word = self.word.max(word);
                if in_body && word > 0 {
                    self.body_words += 1;
                    self.long_words += usize::from(word >= LONG_TOKEN_CELLS);
                }
                if byte.is_none() {
                    return;
                }
                (word, piece, units, at_mark) = (0, 0, 0, None);
                index += 1;
                continue;
            }
            if byte == Some(ESC) {
                index = dw::ansi_sequence_end(cell, index);
                continue;
            }
            let unit = dw::display_unit_at(cell, index);
            let symbol = &cell[index..index + unit.byte_len];
            if let Some(ended) = at_mark.filter(|_| !is_one_of(symbol, CLOSING_PUNCTUATION)) {
                self.piece = self.piece.max(ended);
                piece -= ended;
                at_mark = None;
            }
            word += unit.cell_width;
            piece += unit.cell_width;
            units += usize::from(unit.cell_width > 0);
            // A mark that starts the word, as in `/usr` or `-v`, breaks nothing.
            if units > 1 && is_one_of(symbol, TOKEN_BREAK_MARKS) {
                at_mark = Some(piece);
            }
            index += unit.byte_len;
        }
    }

    /// The narrowest this column can be with every short word whole.
    fn need(&self) -> usize {
        self.piece
            .clamp(MIN_COLUMN_CELLS, WHOLE_WORD_CELLS)
            .min(self.natural)
    }

    /// Whether at least half of the body's words are long tokens.
    fn is_token_heavy(&self) -> bool {
        self.long_words > 0 && self.long_words * 2 >= self.body_words
    }

    /// What a token-heavy column keeps: its longest token, up to `share`.
    fn token_width(&self, share: usize) -> usize {
        self.word.min(share).max(WHOLE_WORD_CELLS).min(self.natural)
    }

    /// From where to where an open column grows. With its words whole that is
    /// from the longest word, up to `word_cap`, to one line; with words
    /// broken, from its need to the longest word.
    fn span(&self, break_words: bool, word_cap: usize) -> (usize, usize) {
        let need = self.need();
        let word = self.word.min(self.natural).max(need);
        if break_words {
            (need, word)
        } else {
            (word.min(word_cap).max(need), self.natural)
        }
    }

    /// The column's width at `scale`, a fraction of its natural width.
    fn scaled(&self, scale: u64, break_words: bool, word_cap: usize) -> usize {
        let (base, target) = self.span(break_words, word_cap);
        let scaled = (self.natural as u128 * u128::from(scale)) >> SCALE_BITS;
        // Below `target`, which is a `usize`.
        let scaled = scaled.min(target as u128) as usize;
        scaled.max(base).min(target)
    }
}

/// Whether `symbol` is one of the ASCII bytes in `set`.
fn is_one_of(symbol: &[u8], set: &[u8]) -> bool {
    matches!(symbol, [byte] if set.contains(byte))
}

fn measure_table_columns(table: &TablePayload) -> Vec<TableColumn> {
    let mut columns = vec![TableColumn::default(); table.column_count];
    for (index, row) in table.rows.iter().enumerate() {
        for (cell, column) in row.cells.iter().zip(&mut columns) {
            column.add_cell(cell.as_bytes(), index > 0);
        }
    }
    columns
}

/// The form of a table, and a grid's column widths.
#[derive(Debug, PartialEq, Eq)]
enum TableLayout {
    Boxed(Vec<usize>),
    Borderless(Vec<usize>),
    Cards,
}

/// The first form in which every column gets its need. `columns` is not empty.
fn choose_table_layout(columns: &[TableColumn], cols: usize) -> TableLayout {
    // `│ ` in front of each column and ` │` after the last.
    let frame = columns.len() * 3 + 1;
    let gaps = (columns.len() - 1) * BORDERLESS_GAP.len();
    if let Some(widths) = fit_table_columns(columns, cols.saturating_sub(frame)) {
        TableLayout::Boxed(widths)
    } else if let Some(widths) = fit_table_columns(columns, cols.saturating_sub(gaps)) {
        TableLayout::Borderless(widths)
    } else {
        TableLayout::Cards
    }
}

/// Fractional bits of the scale the open columns share.
const SCALE_BITS: u32 = 16;

/// Column widths that fill `available`, each between the column's need and
/// its natural width, or `None` when the needs do not fit.
///
/// Columns of paths settle first at their longest token, up to an even share,
/// so that the prose beside them wraps rather than the paths. Then a column
/// that fits an even share of what is left keeps to one line. The others grow
/// by one factor of their natural width, with their words whole while they
/// can be.
fn fit_table_columns(columns: &[TableColumn], available: usize) -> Option<Vec<usize>> {
    if available == 0 {
        return None;
    }
    if columns.iter().map(|column| column.natural).sum::<usize>() <= available {
        return Some(columns.iter().map(|column| column.natural).collect());
    }
    let mut fit = TableFit {
        columns,
        available,
        widths: vec![None; columns.len()],
        settled: 0,
        open: columns.len(),
        open_need: columns.iter().map(TableColumn::need).sum(),
    };
    if fit.open_need > available {
        return None;
    }
    let paths_settled = fit.settle_paths();
    fit.settle_short_columns();
    Some(fit.share_out(paths_settled))
}

/// The widths while they are being chosen: `None` is a column still open.
struct TableFit<'a> {
    columns: &'a [TableColumn],
    available: usize,
    widths: Vec<Option<usize>>,
    settled: usize,
    open: usize,
    open_need: usize,
}

impl TableFit<'_> {
    fn settle(&mut self, index: usize, width: usize) {
        self.widths[index] = Some(width);
        self.settled += width;
        self.open -= 1;
        self.open_need -= self.columns[index].need();
    }

    /// With paths in some columns and prose in others: gives the paths their
    /// tokens, or, where all the prose fits on one line beside them, gives
    /// the prose its line and leaves the paths open. Whether the paths
    /// settled.
    fn settle_paths(&mut self) -> bool {
        let share = self.available / self.columns.len();
        let (paths, prose): (Vec<_>, Vec<_>) = self
            .columns
            .iter()
            .partition::<Vec<&TableColumn>, _>(|column| column.is_token_heavy());
        if paths.is_empty() || prose.is_empty() {
            return false;
        }
        let tokens: usize = paths.iter().map(|column| column.token_width(share)).sum();
        let one_line: usize = prose.iter().map(|column| column.natural).sum();
        let need: usize = prose.iter().map(|column| column.need()).sum();
        let prose_wraps = tokens + one_line > self.available;
        if prose_wraps && tokens + need > self.available {
            return false;
        }
        for (index, column) in self.columns.iter().enumerate() {
            match (column.is_token_heavy(), prose_wraps) {
                (true, true) => self.settle(index, column.token_width(share)),
                (false, false) => self.settle(index, column.natural),
                _ => {}
            }
        }
        prose_wraps
    }

    /// Keeps on one line every column that fits an even share of what is
    /// left, while the other open columns still get their needs. Such a
    /// column takes no more than its share, so the share of the rest grows.
    fn settle_short_columns(&mut self) {
        let mut settled_any = true;
        while settled_any && self.open > 0 {
            settled_any = false;
            let share = (self.available - self.settled) / self.open;
            for (index, column) in self.columns.iter().enumerate() {
                if self.widths[index].is_some() || column.natural > share {
                    continue;
                }
                let others = self.open_need - column.need();
                if self.settled + column.natural + others <= self.available {
                    self.settle(index, column.natural);
                    settled_any = true;
                }
            }
        }
    }

    /// Gives the open columns the rest.
    fn share_out(self, paths_settled: bool) -> Vec<usize> {
        let word_cap = ((self.available - self.settled) / self.open.max(1)).max(WHOLE_WORD_CELLS);
        let open = || {
            let widths = self.widths.iter().zip(self.columns);
            widths.filter_map(|(width, column)| width.is_none().then_some(column))
        };
        let words: usize = open().map(|column| column.span(false, word_cap).0).sum();
        let break_words = self.settled + words > self.available;

        // The largest scale at which they fit. At `high` every open column is
        // at its target, and together those are too wide.
        let mut low: u64 = 0;
        let mut high: u64 = (self.available as u64 + 1) << SCALE_BITS;
        while high - low > 1 {
            let middle = low + (high - low) / 2;
            let scaled: usize = open()
                .map(|column| column.scaled(middle, break_words, word_cap))
                .sum();
            if self.settled + scaled <= self.available {
                low = middle;
            } else {
                high = middle;
            }
        }
        let mut widths: Vec<usize> = self
            .widths
            .iter()
            .zip(self.columns)
            .map(|(width, column)| {
                width.unwrap_or_else(|| column.scaled(low, break_words, word_cap))
            })
            .collect();

        // The cells the rounding left, one each to the columns that can still
        // use one. Paths that settled stay at their tokens.
        let mut left = self.available.saturating_sub(widths.iter().sum());
        while left > 0 {
            let before = left;
            for (width, column) in widths.iter_mut().zip(self.columns) {
                let full = *width >= column.span(break_words, word_cap).1;
                if left == 0 || full || (paths_settled && column.is_token_heavy()) {
                    continue;
                }
                *width += 1;
                left -= 1;
            }
            // A broken invariant is a narrower grid, never a hung paint.
            if left == before {
                break;
            }
        }
        widths
    }
}

/// `ends` is what stands at the left, between two columns and at the right.
fn append_table_border(out: &mut Vec<u8>, ends: [&str; 3], widths: &[usize], rule: &str) {
    let [left, middle, right] = ends;
    append_coloured(out, rule, |out| {
        out.extend_from_slice(left.as_bytes());
        for (index, &width) in widths.iter().enumerate() {
            if index > 0 {
                out.extend_from_slice(middle.as_bytes());
            }
            append_rule(out, width + 2);
        }
        out.extend_from_slice(right.as_bytes());
    });
    out.push(b'\n');
}

fn append_rule(out: &mut Vec<u8>, cells: usize) {
    for _ in 0..cells {
        out.extend_from_slice(RULE);
    }
}

fn render_boxed_grid(table: &TablePayload, widths: &[usize], rule: &str, out: &mut Vec<u8>) {
    let bar = |out: &mut Vec<u8>| {
        append_coloured(out, rule, |out| out.extend_from_slice("│".as_bytes()));
    };
    append_table_border(out, ["┌", "┬", "┐"], widths, rule);
    for row in 0..table.rows.len() {
        if row > 0 {
            append_table_border(out, ["├", "┼", "┤"], widths, rule);
        }
        let cells = wrap_table_row(table, row, widths);
        for line in 0..row_height(&cells) {
            bar(out);
            for (col, (cell, &width)) in cells.iter().zip(widths).enumerate() {
                out.push(b' ');
                let alignment = cell_alignment(table, row, col);
                append_grid_cell(out, cell.get(line), width, alignment, row == 0, true);
                out.push(b' ');
                bar(out);
            }
            out.push(b'\n');
        }
    }
    append_table_border(out, ["└", "┴", "┘"], widths, rule);
}

/// A grid whose columns stand two cells apart, with a dim rule under its
/// header. A blank line goes between the rows of its body once one of them
/// wraps, so that the lines of a row stay together.
fn render_borderless_grid(table: &TablePayload, widths: &[usize], rule: &str, out: &mut Vec<u8>) {
    append_borderless_row(out, table, 0, widths);
    append_dim(out, rule, |out| {
        for (col, &width) in widths.iter().enumerate() {
            if col > 0 {
                out.extend_from_slice(BORDERLESS_GAP);
            }
            append_rule(out, width);
        }
    });
    out.push(b'\n');

    let mut wraps = false;
    let mut body = Vec::new();
    for row in 1..table.rows.len() {
        let mut lines = Vec::new();
        wraps |= append_borderless_row(&mut lines, table, row, widths) > 1;
        body.push(lines);
    }
    let between: &[u8] = if wraps { b"\n" } else { b"" };
    out.extend_from_slice(&body.join(between));
}

/// Writes one row of a borderless grid, and returns its height.
fn append_borderless_row(
    out: &mut Vec<u8>,
    table: &TablePayload,
    row: usize,
    widths: &[usize],
) -> usize {
    let cells = wrap_table_row(table, row, widths);
    let height = row_height(&cells);
    for line in 0..height {
        for (col, (cell, &width)) in cells.iter().zip(widths).enumerate() {
            if col > 0 {
                out.extend_from_slice(BORDERLESS_GAP);
            }
            let alignment = cell_alignment(table, row, col);
            let last = col + 1 == widths.len();
            append_grid_cell(out, cell.get(line), width, alignment, row == 0, !last);
        }
        out.push(b'\n');
    }
    height
}

fn wrap_table_row<'a>(
    table: &'a TablePayload,
    row: usize,
    widths: &[usize],
) -> Vec<Vec<TableCellLine<'a>>> {
    widths
        .iter()
        .enumerate()
        .map(|(col, &width)| wrap_table_cell(table_cell(table, row, col), width))
        .collect()
}

fn row_height(cells: &[Vec<TableCellLine<'_>>]) -> usize {
    cells.iter().map(Vec::len).max().unwrap_or(1)
}

/// A header is on the left; the body follows its column.
fn cell_alignment(table: &TablePayload, row: usize, col: usize) -> TableColumnAlign {
    match table.alignments.get(col) {
        Some(&alignment) if row > 0 => alignment,
        _ => TableColumnAlign::Left,
    }
}

/// Writes one line of a grid's cell at `width`, or blanks below its last
/// line. `filled` is false for the last column of a borderless grid, which
/// ends with its text.
fn append_grid_cell(
    out: &mut Vec<u8>,
    line: Option<&TableCellLine<'_>>,
    width: usize,
    alignment: TableColumnAlign,
    header: bool,
    filled: bool,
) {
    let pad = width.saturating_sub(line.map_or(0, |line| line.width));
    let before = match (line, alignment) {
        (None, _) | (_, TableColumnAlign::Left) => 0,
        (_, TableColumnAlign::Right) => pad,
        (_, TableColumnAlign::Center) => pad / 2,
    };
    out.resize(out.len() + before, b' ');
    if let Some(line) = line {
        append_table_cell_line(out, line, header);
    }
    if filled {
        out.resize(out.len() + (pad - before), b' ');
    }
}

/// Each row of the body as fields, a dim rule between two rows. A field is
/// `Label: value` where that is one line, and else its value stands under its
/// label. A table with no body shows its labels.
fn render_cards(table: &TablePayload, width: usize, rule: &str, out: &mut Vec<u8>) {
    let columns = 0..table.column_count;
    if table.rows.len() == 1 {
        for col in columns {
            append_wrapped_lines(out, table_cell(table, 0, col), width, 0, true);
        }
        return;
    }
    for row in 1..table.rows.len() {
        if row > 1 {
            append_dim(out, rule, |out| append_rule(out, width));
            out.push(b'\n');
        }
        for col in columns.clone() {
            append_card_field(
                out,
                table_cell(table, 0, col),
                table_cell(table, row, col),
                width,
            );
        }
    }
}

fn append_card_field(out: &mut Vec<u8>, label: &[u8], value: &[u8], width: usize) {
    let label_width = dw::visible_width_ignoring_ansi(label);
    let value_width = dw::visible_width_ignoring_ansi(value);
    if !label.contains(&TABLE_CELL_LINE_BREAK) && label_width + 2 + value_width <= width {
        if let [line] = wrap_table_cell(value, value_width.max(1))[..] {
            append_table_cell_line(out, &TableCellLine::whole(label), true);
            out.push(b':');
            if value_width > 0 {
                out.push(b' ');
                append_table_cell_line(out, &line, false);
            }
            out.push(b'\n');
            return;
        }
    }
    append_wrapped_lines(out, label, width, 0, true);
    if value_width > 0 {
        // Too narrow for the indent and a legible value: no indent.
        let indent = if width >= CARD_INDENT + MIN_COLUMN_CELLS {
            CARD_INDENT
        } else {
            0
        };
        append_wrapped_lines(out, value, width - indent, indent, false);
    }
}

fn append_wrapped_lines(out: &mut Vec<u8>, text: &[u8], width: usize, indent: usize, header: bool) {
    for line in wrap_table_cell(text, width) {
        out.resize(out.len() + indent, b' ');
        append_table_cell_line(out, &line, header);
        out.push(b'\n');
    }
}

/// One or two columns: each field, or each label of a table with no body, as
/// one line cut to the width.
fn render_cut_fields(table: &TablePayload, width: usize, out: &mut Vec<u8>) {
    for row in table.rows.len().min(2) - 1..table.rows.len() {
        for col in 0..table.column_count {
            let mut field = Vec::new();
            append_table_cell_line(
                &mut field,
                &TableCellLine::whole(table_cell(table, 0, col)),
                false,
            );
            if row > 0 {
                field.extend_from_slice(b": ");
                field.extend_from_slice(table_cell(table, row, col));
            }
            let first_line = field.split(|&byte| byte == TABLE_CELL_LINE_BREAK).next();
            let cut = dw::prefix_by_width_ignoring_ansi(first_line.unwrap_or_default(), width);
            append_table_cell_line(out, &TableCellLine::whole(cut), false);
            out.push(b'\n');
        }
    }
}

/// One line of a wrapped cell. `text` borrows the cell; the rest is what the
/// line needs to be drawn on its own.
#[derive(Debug, Clone, Copy)]
struct TableCellLine<'a> {
    text: &'a [u8],
    width: usize,
    /// The styles and the link still open from the lines above it.
    style: CellSgr<'a>,
    hyperlink: Option<&'a [u8]>,
    /// Whether the line resets its styles before what follows it.
    close_style: bool,
}

impl<'a> TableCellLine<'a> {
    /// `text` as one line, nothing open in front of it.
    fn whole(text: &'a [u8]) -> Self {
        let (mut style, mut hyperlink) = (CellSgr::default(), None);
        Self {
            text,
            width: dw::visible_width_ignoring_ansi(text),
            style: CellSgr::default(),
            hyperlink: None,
            close_style: track_table_cell_escapes(text, &mut style, &mut hyperlink),
        }
    }
}

/// A cell as lines no wider than `width`: a new one at each of its own line
/// breaks, then at the last space that fits, then after a long word's mark,
/// and inside a word only when it has none. A caller's `width` holds the
/// cell's widest glyph.
fn wrap_table_cell(cell: &[u8], width: usize) -> Vec<TableCellLine<'_>> {
    let mut lines = Vec::new();
    let mut style = CellSgr::default();
    let mut hyperlink = None;
    for line in cell.split(|&byte| byte == TABLE_CELL_LINE_BREAK) {
        let first = lines.len();
        let rest = wrap_table_cell_line(line, width, &mut lines, &mut style, &mut hyperlink);
        if lines.len() == first {
            lines.push(TableCellLine {
                text: b"",
                width: 0,
                style,
                hyperlink,
                close_style: style.is_active(),
            });
        }
        // What opens or closes after the line's last glyph is the next line's.
        track_table_cell_escapes(rest, &mut style, &mut hyperlink);
    }
    lines
}

/// Wraps one line of a cell into `lines`, and returns what is left after its
/// last glyph.
fn wrap_table_cell_line<'a>(
    line: &'a [u8],
    width: usize,
    lines: &mut Vec<TableCellLine<'a>>,
    style: &mut CellSgr<'a>,
    hyperlink: &mut Option<&'a [u8]>,
) -> &'a [u8] {
    let mut remaining = line;
    while let Some(glyph) = first_code_glyph(remaining) {
        let mut text = table_cell_cut(remaining, width);
        if !has_table_cell_text(text) {
            // A leading space is a break like any other, not a line of its own.
            // Skipping from the space itself always consumes input, even when
            // zero-width units precede it.
            if remaining[glyph.start] == b' ' {
                track_table_cell_escapes(&remaining[..glyph.start], style, hyperlink);
                let next = skip_table_cell_break(&remaining[glyph.start..], style, hyperlink);
                debug_assert!(next.len() < remaining.len());
                remaining = next;
                continue;
            }
            text = &remaining[..glyph.start + glyph.len];
        }
        debug_assert!(!text.is_empty());
        let mut line = TableCellLine {
            text,
            width: dw::visible_width_ignoring_ansi(text),
            style: *style,
            hyperlink: *hyperlink,
            close_style: false,
        };
        let styled = track_table_cell_escapes(text, style, hyperlink);
        line.close_style = styled || style.is_active();
        lines.push(line);
        remaining = skip_table_cell_break(&remaining[text.len()..], style, hyperlink);
    }
    remaining
}

fn has_table_cell_text(text: &[u8]) -> bool {
    let mut index = 0;
    while let Some(glyph) = first_code_glyph(&text[index..]) {
        if text[index + glyph.start] != b' ' {
            return true;
        }
        index += glyph.start + glyph.len;
    }
    false
}

/// The part of `text` its next line takes: up to the last space that fits, or
/// as much of a word as [`long_word_cut`] gives one wider than the line.
fn table_cell_cut(text: &[u8], width: usize) -> &[u8] {
    let fits = dw::prefix_by_width_ignoring_ansi(text, width).len();
    let at_space = dw::wrap_cut_ignoring_ansi(text, width);
    if fits == text.len() || text[fits] == b' ' || at_space.len() < fits {
        return at_space;
    }
    &text[..long_word_cut(text, fits)]
}

/// Where a word ends its line when `fits` bytes of it fit: after its last
/// mark there, or else at `fits`. Where only closing punctuation would be
/// left for the next line, the word's last other glyph goes with it, and the
/// cut is at the last mark in front of that glyph if there is one.
fn long_word_cut(text: &[u8], fits: usize) -> usize {
    let mut after_mark = None;
    // Where the last glyph that closes nothing starts, once the line keeps
    // another one, and the mark in front of it.
    let mut last_glyph = None;
    let mut has_glyph = false;
    let mut units = 0;
    let mut index = 0;
    while index < fits {
        if text[index] == ESC {
            index = dw::ansi_sequence_end(text, index);
            continue;
        }
        let unit = dw::display_unit_at(text, index);
        let symbol = &text[index..index + unit.byte_len];
        if unit.cell_width > 0 {
            units += 1;
            if !is_one_of(symbol, CLOSING_PUNCTUATION) {
                if has_glyph {
                    last_glyph = Some(after_mark.unwrap_or(index));
                }
                has_glyph = true;
            }
        }
        index += unit.byte_len;
        if units > 1 && is_one_of(symbol, TOKEN_BREAK_MARKS) {
            after_mark = Some(index);
        }
    }
    let cut = after_mark.unwrap_or(fits);
    match last_glyph {
        Some(earlier) if leaves_only_punctuation(&text[cut..]) => earlier,
        _ => cut,
    }
}

/// Whether the word goes on with closing punctuation and nothing else.
fn leaves_only_punctuation(rest: &[u8]) -> bool {
    let mut index = 0;
    let mut seen = false;
    while index < rest.len() && rest[index] != b' ' {
        if rest[index] == ESC {
            index = dw::ansi_sequence_end(rest, index);
            continue;
        }
        if !CLOSING_PUNCTUATION.contains(&rest[index]) {
            return false;
        }
        seen = true;
        index += 1;
    }
    seen
}

/// Drops the spaces at a break. Escapes among them only update the carried
/// state, which the next line reopens.
fn skip_table_cell_break<'a>(
    text: &'a [u8],
    style: &mut CellSgr<'a>,
    hyperlink: &mut Option<&'a [u8]>,
) -> &'a [u8] {
    let mut index = 0;
    while index < text.len() {
        if text[index] == b' ' {
            index += 1;
        } else if text[index] == ESC {
            let end = dw::ansi_sequence_end(text, index);
            track_table_cell_escapes(&text[index..end], style, hyperlink);
            index = end;
        } else {
            break;
        }
    }
    &text[index..]
}

/// Returns whether `text` sets SGR state. Lines that do are reset before the
/// border even when the tracker cannot restore the style they set.
fn track_table_cell_escapes<'a>(
    text: &'a [u8],
    style: &mut CellSgr<'a>,
    hyperlink: &mut Option<&'a [u8]>,
) -> bool {
    let mut styled = false;
    let mut index = 0;
    while let Some(start) = index_of_scalar_pos(text, index, ESC) {
        let end = dw::ansi_sequence_end(text, start);
        let sequence = &text[start..end];
        if sequence.len() > 2 && sequence[1] == b'[' && sequence[sequence.len() - 1] == b'm' {
            styled = true;
        }
        style.apply(sequence);
        match link_change(sequence) {
            Some(LinkChange::Open) => *hyperlink = Some(sequence),
            Some(LinkChange::Close) => *hyperlink = None,
            None => {}
        }
        index = end;
    }
    styled
}

/// Writes a line that needs nothing before it and leaves nothing open, not
/// even around the padding after it. It takes back the link of the lines
/// above only when its first glyph is still in that link.
fn append_table_cell_line(out: &mut Vec<u8>, line: &TableCellLine<'_>, header: bool) {
    if line.style.is_active() {
        line.style.write_opens(out);
    }
    let (first, last) = glyph_bounds(line.text).unwrap_or((line.text.len(), 0));
    let carried = line
        .hyperlink
        .filter(|_| first < last && !changes_link(&line.text[..first]));
    if let Some(open) = carried {
        out.extend_from_slice(open);
    }
    let mut text = Vec::new();
    let in_link = append_linked_text(&mut text, line.text, last, carried.is_some());
    if header {
        write_table_header_cell(out, &text);
    } else {
        out.extend_from_slice(&text);
    }
    if line.close_style {
        out.extend_from_slice(RESET);
    }
    if in_link {
        out.extend_from_slice(OSC8_CLOSE);
    }
}

fn changes_link(text: &[u8]) -> bool {
    let mut index = 0;
    while let Some(start) = index_of_scalar_pos(text, index, ESC) {
        index = dw::ansi_sequence_end(text, start);
        if link_change(&text[start..index]).is_some() {
            return true;
        }
    }
    false
}

/// Where the first glyph of `text` starts and its last one ends.
fn glyph_bounds(text: &[u8]) -> Option<(usize, usize)> {
    let mut bounds = None;
    let mut index = 0;
    while let Some(glyph) = first_code_glyph(&text[index..]) {
        let start = index + glyph.start;
        index = start + glyph.len;
        bounds = Some((bounds.map_or(start, |(first, _)| first), index));
    }
    bounds
}

/// Copies one line's text without a link it holds no glyph of: a close with
/// nothing to close, and an open after the last glyph, which ends at `last`.
/// `in_link` says whether a link is open in front of it. Returns whether one
/// is after it.
fn append_linked_text(out: &mut Vec<u8>, text: &[u8], last: usize, mut in_link: bool) -> bool {
    let mut copied = 0;
    let mut index = 0;
    while let Some(start) = index_of_scalar_pos(text, index, ESC) {
        index = dw::ansi_sequence_end(text, start);
        let keep = match link_change(&text[start..index]) {
            None => continue,
            Some(LinkChange::Close) => std::mem::take(&mut in_link),
            Some(LinkChange::Open) => {
                let holds_text = start < last;
                in_link |= holds_text;
                holds_text
            }
        };
        if !keep {
            out.extend_from_slice(&text[copied..start]);
            copied = index;
        }
    }
    out.extend_from_slice(&text[copied..]);
    in_link
}

/// The cell at `row`, `col`, or nothing for a ragged row.
fn table_cell(table: &TablePayload, row: usize, col: usize) -> &[u8] {
    table
        .rows
        .get(row)
        .and_then(|row| row.cells.get(col))
        .map_or(&b""[..], |cell| cell.as_bytes())
}

// ---------------------------------------------------------------------------
// Cell SGR carry (`assistant/pacer.zig:42-163`) and OSC 8 links
// ---------------------------------------------------------------------------

const OSC8_PREFIX: &[u8] = b"\x1b]8;";
const OSC8_CLOSE: &[u8] = b"\x1b]8;;\x1b\\";

/// Upstream's `assistant_pacer.SgrState`: which of bold, dim, italic,
/// underline and strike are on, and the foreground open, as a wrapped cell
/// must re-open them on its next line.
///
/// Upstream stores a foreground as one of the theme's inline-code or link
/// slots, re-resolved when it is written, or as up to 24 bytes of anything
/// else (`pacer.zig:101-110`). Within one render the theme cannot change, so
/// the slot re-resolves to the bytes that set it; this keeps those bytes,
/// which needs no theme here. The one place that differs: a foreground open
/// longer than 24 bytes that is *not* a theme slot. Upstream ignores it and
/// keeps the previous foreground; this carries it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CellSgr<'a> {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    fg: Option<&'a [u8]>,
}

/// Upstream's `writeOpens` buffer (`transcript_blocks.zig:1530`): an open that
/// would not fit is skipped.
const REOPEN_CAPACITY: usize = 64;

impl<'a> CellSgr<'a> {
    pub(crate) fn is_active(&self) -> bool {
        self.bold || self.dim || self.italic || self.underline || self.strike || self.fg.is_some()
    }

    /// Updates from one complete escape sequence; anything but an SGR is
    /// ignored (`pacer.zig:64-117`).
    pub(crate) fn apply(&mut self, seq: &'a [u8]) {
        if seq.len() < 3 || seq[0] != ESC || seq[1] != b'[' || seq[seq.len() - 1] != b'm' {
            return;
        }
        let body = &seq[2..seq.len() - 1];

        if body.is_empty() || body == b"0" {
            *self = Self::default();
            return;
        }

        // Exact full-body match against the known single-parameter codes the
        // markdown renderer emits; multi-parameter SGRs (e.g. "1;38;5;245")
        // count for every attribute and the colour they carry.
        match body {
            b"1" => self.bold = true,
            b"2" => self.dim = true,
            b"3" => self.italic = true,
            b"4" => self.underline = true,
            b"9" => self.strike = true,
            b"22" => {
                self.bold = false;
                self.dim = false;
            }
            b"23" => self.italic = false,
            b"24" => self.underline = false,
            b"29" => self.strike = false,
            b"39" => self.fg = None,
            _ => {
                if body.contains(&b';') {
                    let mut params = body.split(|&byte| byte == b';');
                    while let Some(param) = params.next() {
                        if param == b"38" || param == b"48" {
                            // Skip the colour space and value parameters so
                            // their digits are not mistaken for attributes.
                            if let Some(space) = params.next() {
                                let skip = if space == b"2" { 3 } else { 1 };
                                for _ in 0..skip {
                                    params.next();
                                }
                            }
                            continue;
                        }
                        match param {
                            b"1" => self.bold = true,
                            b"2" => self.dim = true,
                            b"3" => self.italic = true,
                            b"4" => self.underline = true,
                            b"9" => self.strike = true,
                            _ => {}
                        }
                    }
                }
                if has_foreground_color(body) {
                    self.fg = Some(seq);
                }
            }
        }
    }

    /// The opens that restore this state, bold first and the foreground last
    /// (`pacer.zig:132-162`).
    pub(crate) fn write_opens(&self, out: &mut Vec<u8>) {
        let mut written = 0;
        let mut append = |src: &[u8]| {
            if written + src.len() <= REOPEN_CAPACITY {
                out.extend_from_slice(src);
                written += src.len();
            }
        };
        if self.bold {
            append(b"\x1b[1m");
        }
        if self.dim {
            append(b"\x1b[2m");
        }
        if self.italic {
            append(b"\x1b[3m");
        }
        if self.underline {
            append(b"\x1b[4m");
        }
        if self.strike {
            append(b"\x1b[9m");
        }
        if let Some(fg) = self.fg {
            append(fg);
        }
    }
}

/// True when an SGR body sets a foreground: a `38` extended colour or a basic
/// 30-37/90-97, combined forms included (`pacer.zig:121-129`).
fn has_foreground_color(body: &[u8]) -> bool {
    body.split(|&byte| byte == b';').any(|param| {
        param == b"38"
            || zig_parse_u8(param)
                .is_some_and(|value| (30..=37).contains(&value) || (90..=97).contains(&value))
    })
}

/// `std.fmt.parseInt(u8, param, 10)` as Zig 0.16 reads it: an optional sign,
/// decimal digits with `_` separators between them, and overflow as failure.
/// A negative value parses only when it is zero.
fn zig_parse_u8(param: &[u8]) -> Option<u8> {
    let (negative, digits) = match param.first() {
        Some(b'+') => (false, &param[1..]),
        Some(b'-') => (true, &param[1..]),
        _ => (false, param),
    };
    if digits.is_empty() || digits[0] == b'_' || digits[digits.len() - 1] == b'_' {
        return None;
    }
    let mut value: u8 = 0;
    for &byte in digits {
        if byte == b'_' {
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(byte - b'0')?;
    }
    if negative && value != 0 {
        return None;
    }
    Some(value)
}

/// What one OSC 8 sequence does to the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkChange {
    Open,
    Close,
}

/// What `sequence`, one whole escape sequence, does to the link: an OSC 8 with
/// a target opens one, and one with none closes it (`link_rows.zig:26-46`).
/// `None` for anything a terminal does not read as either.
fn link_change(sequence: &[u8]) -> Option<LinkChange> {
    let body = sequence.strip_prefix(OSC8_PREFIX)?;
    let body = body
        .strip_suffix(b"\x07")
        .or_else(|| body.strip_suffix(b"\x1b\\"))?;
    let separator = body.iter().position(|&byte| byte == b';')?;
    Some(if separator + 1 == body.len() {
        LinkChange::Close
    } else {
        LinkChange::Open
    })
}

// ---------------------------------------------------------------------------
// Byte helpers
// ---------------------------------------------------------------------------

fn index_of_scalar_pos(text: &[u8], start: usize, needle: u8) -> Option<usize> {
    text.get(start..)?
        .iter()
        .position(|&byte| byte == needle)
        .map(|offset| start + offset)
}

/// The renderers cut their `&str` input only at ASCII bytes and at display
/// unit boundaries, and insert only ASCII and whole glyphs, so the output is
/// valid UTF-8 whenever the input is. The one exception is an escape that runs
/// into a multi-byte character (`ESC` followed by a non-ASCII byte, which
/// `ansi_sequence_end` ends one byte in); the lossy fallback shows that as
/// U+FFFD rather than panicking in the paint path.
fn into_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    //! Upstream's tests for these renderers are ported first, with their
    //! inputs and expected bytes unchanged (`transcript_blocks.zig:3380-3640,
    //! 4557-4934`); the two that read a terminal emulator's cells read the
    //! same colours through [`super::super::pacer::SgrState`] instead.
    //!
    //! The rest compare against upstream's own output. [`FX_GOLDENS`] and
    //! the [`UPSTREAM_SWEEPS`] hashes were produced by fx `c1db9191` itself:
    //! a test added to a scratch copy of `transcript_blocks.zig` rendered
    //! these exact inputs with `renderCodeBlockForTranscriptWithTheme`,
    //! `renderThematicRuleForTranscript`, and
    //! `assistant_wrap.prefixStructuralRows`, under Zig 0.16 with upstream's
    //! default (dark, unpinned) theme. The `cells_*` goldens carry inline
    //! code's open of v0.0.16 (`ESC[38;5;255m`, `5e32bce2`).
    //!
    //! The tables are fx v0.0.21's (`1790ba8e6`, Zig 0.17.1): a scratch
    //! program over its `parseTablePayload` and `renderTableForTranscript`
    //! rendered [`FX_TABLES`] and [`FX_TABLE_ROWS`]
    //! (`.prd/v1/receipts/tables/README.md`). Its presenter spells three
    //! escapes in another way -- inline code `38;5;00255`, a link's underline
    //! before its colour, a header cell's own bold left out -- which draw the
    //! same cells, so the layout is compared twice: over fx's cells byte for
    //! byte, and over this presenter's cells as the text a reader sees.

    use super::*;
    use crate::tui::theme::Drawn as _;

    use crate::markdown::theme::{FX_DARK, FX_LIGHT};
    use crate::markdown::{parse_table_payload, Styles};
    use crate::tui::check::Color;
    use crate::tui::pacer::SgrState;

    const LONG_ZIG: &str = "fn main() void {\n    const greeting = \"hello\"; // greet the world before returning to the caller\n\tconst wide = \"\u{6f22}\u{5b57}\u{304b}\u{306a}\";\n\n    return;\n}\n";
    const SHORT_ZIG: &str = "fn f() void {\n    x = \"ab\"; // note\n\ty = \"\u{6f22}\";\n}\n";
    const DIFF_SRC: &str = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-old line\n+new line\n context\n";
    const CJK_SRC: &str = " //abcdefghijklmnop\u{6f22}";
    const READY_SRC: &str = "  const value = \"ready\"; // comment \u{6f22}";
    const TS_SRC: &str =
        "const hook = await resumeHook(token, { cleanup: true } as CleanupSignal);";
    const UNLABELED_SRC: &str = "plain words\n  indented line\n";
    const PREFIX_SRC: &str = "a\n\n\tb\n\x1b[2m\x1b[22m\n c\x1b[0m";

    const LINK_SRC: &str = concat!(
        "| Name | Notes |\n",
        "|------|-------|\n",
        "| api | see `alpha beta gamma delta` and [the project documentation](https://example.com/docs) ",
        "or [spaced reference](<https://example.com/a b>) now |\n",
    );
    const DECISION_SRC: &str = concat!(
        "| # | Choice | Direct consequences |\n",
        "|---|--------|---------------------|\n",
        "| 1 | **Change:** on reopen, an unfinished turn gets `turn_interrupted{reason: crash}`; it's never cut | `recovery.json` and `recovery.asked` go away. The adapter handles a turn that ends in a tool call with no result |\n",
        "| 8 | **Keep:** forks start only at turn boundaries (or turn 0) | Mid-turn forks deferred |\n",
    );
    const ALIGN_SRC: &str =
        "| Name | Count | Mid |\n|:--|--:|:-:|\n| api | 7 | x |\n| web service | 12345 | yy |\n";
    const BOLD_SRC: &str = "| prefix __strong__ suffix |\n|------|\n| value |\n";
    const CJK_TABLE_SRC: &str = "| \u{540d}\u{524d} | \u{8aac}\u{660e} |\n|---|---|\n| \u{6f22}\u{5b57} | \u{9577}\u{3044}\u{8aac}\u{660e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}\u{3067}\u{3059} |\n";
    const RAGGED_SRC: &str = "| Name | Notes |\n|------|-------|\n| a | `foo bar` x |\n| b |\n";
    const ZWJ_SRC: &str = "| S |\n|---|\n| \u{1F469}\u{200D}\u{1F4BB} |\n";
    const HEADER_ONLY_SRC: &str = "| Only |\n|------|\n";
    const PATH_SRC: &str = "| File | What changes there |\n|---|---|\n| `crates/session/src/store/fork_point.rs` | The fork keeps the history up to the prompt that was picked, and nothing after it |\n| `docs/guides/moving-a-session.md` | One paragraph about folders |\n";
    const KOREAN_SRC: &str = "| 번호 | 항목 | 설명 | 담당 | 상태 |\n|--:|---|---|---|:-:|\n| 1 | 로그인 흐름 | 토큰이 만료되면 **다시 로그인**을 묻고, 입력하던 글은 그대로 둔다. | 지원팀 | 완료 |\n| 12 | 표 그리기 | 좁은 화면에서는 `src/tui/blocks.rs`가 카드로 바꾼다 | 화면팀 | 진행 중 |\n";
    const NARROW_SRC: &str = "| Day | Low | High | Wind | Rain | Sun | Moon |\n|---|--:|--:|--:|--:|:-:|:-:|\n| Mon | 11 | 19 | 4 | 0 | yes | new |\n| Tue | 9 | 17 | 12 | 3 | no | new |\n";
    const BREAK_SRC: &str = "| Step<br>name | Result |\n|---|---|\n| one<br/>two <BR /> three | **bold<br>still bold** and `a<br>b` |\n| \\<br> stays | <br>after an empty line<br><br>end |\n";
    const TOKEN_SRC: &str = "| Key | Meaning |\n|---|---|\n| release-candidate_build-number, | /usr/local/share/applications (default). |\n| -v | internationalization-of-everything!? |\n| supercalifragilisticexpialidocious... | 0123456789abcdef0123456789abcdef |\n";
    const TWO_LINKS_SRC: &str = "| [Guide to the settings](https://example.com/guide) | Where |\n|---|---|\n| [first link](https://example.com/one) [second link](https://example.com/two) | [가나다 라마바사](https://example.com/ko) 끝 |\n";
    const TWO_HEADERS_SRC: &str =
        "| First header | Second [header](https://example.com/h) |\n|---|---|\n";
    const TAB_SRC: &str = "| a\tb | c |\n|---|---|\n| one\t\ttwo words | \tthree |\n";

    /// Every code fixture, with its fence label.
    const CODE_CASES: [(&str, &str); 12] = [
        ("zig", LONG_ZIG),
        ("zig", SHORT_ZIG),
        ("diff", DIFF_SRC),
        ("zig", CJK_SRC),
        ("", UNLABELED_SRC),
        ("zig", ""),
        ("Zig", READY_SRC),
        ("", TS_SRC),
        ("python", "def ready():\n    return True"),
        ("typescript", "x"),
        ("\u{6f22}", "x"),
        ("brainfuck", "+++[>+++<-]"),
    ];

    /// One table as fx v0.0.21 draws it: its cells as [`cells_dump`] spells
    /// them, and [`Fnv`] hashes of the table at 3 to 120 columns, of its
    /// transcript rows at 5 to 120, and of its text without escapes at 0 to
    /// 120. The tables are parsed in order with one link counter from 1.
    struct FxTable {
        source: &'static str,
        cells: &'static str,
        table: u64,
        rows: u64,
        plain: u64,
    }

    fn code(language: &str, code: &str) -> CodeBlockPayload {
        CodeBlockPayload {
            language: language.to_owned(),
            code: code.to_owned(),
        }
    }

    fn table(source: &str) -> TablePayload {
        parse_table_payload(source, &Styles::default(), &mut 1)
    }

    /// The sources of [`FX_TABLES`] parsed with one link counter starting at 1.
    fn fixture_tables() -> Vec<TablePayload> {
        let styles = Styles::default();
        let mut link_id = 1;
        FX_TABLES
            .iter()
            .map(|fx| parse_table_payload(fx.source, &styles, &mut link_id))
            .collect()
    }

    /// The payload [`cells_dump`] spelled.
    fn payload_from_dump(dump: &str) -> TablePayload {
        let (rows, alignments) = dump
            .split_once('\u{1d}')
            .expect("a dump ends in alignments");
        let rows = rows
            .split('\u{1e}')
            .map(|row| crate::markdown::TableRow {
                cells: row.split('\u{1f}').map(str::to_owned).collect(),
            })
            .collect();
        let alignments: Vec<_> = alignments
            .chars()
            .map(|letter| match letter {
                'r' => TableColumnAlign::Right,
                'c' => TableColumnAlign::Center,
                _ => TableColumnAlign::Left,
            })
            .collect();
        TablePayload {
            rows,
            column_count: alignments.len(),
            alignments,
        }
    }

    /// `rendered` without its escape sequences.
    fn plain(rendered: &str) -> String {
        let bytes = rendered.as_bytes();
        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == ESC {
                index = dw::ansi_sequence_end(bytes, index);
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(out).expect("whole characters")
    }

    fn rows(rendered: &str) -> std::str::Split<'_, char> {
        rendered.split('\n')
    }

    fn width(row: &str) -> usize {
        dw::visible_width_ignoring_ansi(row.as_bytes())
    }

    fn assert_rows_within(rendered: &str, cols: u16, what: &str) {
        for row in rows(rendered) {
            assert!(
                width(row) <= usize::from(cols),
                "{what} at {cols}: {row:?} is {} wide",
                width(row)
            );
        }
    }

    // -----------------------------------------------------------------------
    // Code block: upstream's tests (`transcript_blocks.zig:3380-3640`)
    // -----------------------------------------------------------------------

    #[test]
    fn code_block_dims_solid_horizontal_rules_without_side_rails() {
        assert_eq!(
            render_code_block(&code("zig", "x"), 80, &FX_DARK),
            concat!(
                "\x1b[2m─ zig ─\x1b[22m\n",
                "x\n",
                "\x1b[2m───────\x1b[22m\n",
            )
        );
        assert_eq!(
            render_code_block(&code("", "x"), 80, &FX_DARK),
            concat!("\x1b[2m──────\x1b[22m\n", "x\n", "\x1b[2m──────\x1b[22m\n",)
        );
        assert_eq!(
            render_code_block(&code("typescript", "x"), 8, &FX_DARK),
            concat!(
                "\x1b[2m─ type ─\x1b[22m\n",
                "x\n",
                "\x1b[2m────────\x1b[22m\n",
            )
        );
        assert_eq!(
            render_code_block(&code("\u{6f22}", "x"), 6, &FX_DARK),
            concat!("\x1b[2m─ 漢 ─\x1b[22m\n", "x\n", "\x1b[2m──────\x1b[22m\n",)
        );
    }

    #[test]
    fn code_block_bounds_highlighted_rows_across_every_supported_width() {
        let block = code("Zig", READY_SRC);
        for cols in 1..=80 {
            assert_rows_within(&render_code_block(&block, cols, &FX_DARK), cols, "ready");
        }
    }

    #[test]
    fn code_block_highlights_registered_profiles_without_styling_unknown_labels() {
        let highlighted = render_code_block(&code("Zig", "const value = 1;"), 80, &FX_DARK);
        assert!(highlighted.contains("\x1b[38;5;252mconst\x1b[39m"));

        let python = render_code_block(
            &code("python", "def ready():\n    return True"),
            80,
            &FX_DARK,
        );
        assert!(python.contains("\x1b[2m─ python ─"));
        assert!(python.contains("\x1b[38;5;252mdef\x1b[39m"));

        let raw = render_code_block(&code("brainfuck", "+++[>+++<-]"), 80, &FX_DARK);
        assert!(!raw.contains("\x1b[38;5;"));
        assert!(raw.contains("+++[>+++<-]"));
    }

    #[test]
    fn semantic_code_blocks_use_the_light_syntax_palette_when_requested() {
        let rendered = code_block_row_bytes(
            &code("zig", "const value = \"ready\"; // comment"),
            80,
            &FX_LIGHT,
        );
        assert!(rendered.contains("\x1b[38;5;238mconst\x1b[39m"));
        assert!(rendered.contains("\x1b[38;5;241m\"ready\"\x1b[39m"));
        assert!(rendered.contains("\x1b[38;5;243m// comment\x1b[39m"));
    }

    #[test]
    fn code_block_infers_registered_high_confidence_code_blocks() {
        let unlabeled = render_code_block(&code("", TS_SRC), 100, &FX_DARK);
        assert!(unlabeled.contains("\x1b[2m─ ts ─"));
        assert!(unlabeled.contains("\x1b[38;5;252mconst\x1b[39m"));
        assert!(unlabeled.contains("\x1b[38;5;252mawait\x1b[39m"));

        let json = render_code_block(&code("", "{\"ready\": true}"), 100, &FX_DARK);
        assert!(json.contains("\x1b[2m─ json ─"));
        assert!(json.contains("\x1b[38;5;250m\"ready\"\x1b[39m"));

        let ambiguous = render_code_block(&code("", "const value = 1;"), 100, &FX_DARK);
        assert!(!ambiguous.contains("\x1b[2mts\x1b[22m"));
        assert!(!ambiguous.contains("\x1b[38;5;"));

        let explicit_unknown = render_code_block(&code("brainfuck", TS_SRC), 100, &FX_DARK);
        assert!(explicit_unknown.contains("\x1b[2m─ brainfuck ─"));
        assert!(!explicit_unknown.contains("\x1b[38;5;"));
    }

    /// Plays `rendered` through an SGR tracker the way a terminal would and
    /// calls `cell` with the colour each display unit is painted in, then
    /// checks that no row leaves a colour open past its end.
    fn paint(rendered: &str, mut cell: impl FnMut(&str, Color)) {
        let mut sgr = SgrState::default();
        for row in rows(rendered) {
            let bytes = row.as_bytes();
            let mut index = 0;
            while index < bytes.len() {
                if bytes[index] == ESC {
                    let end = dw::ansi_sequence_end(bytes, index);
                    sgr.observe(&row[index..end]);
                    index = end;
                    continue;
                }
                let unit = dw::display_unit_at(bytes, index);
                let color = sgr.color().expect("a colour this crate emits");
                cell(&row[index..index + unit.byte_len], color);
                index += unit.byte_len;
            }
            assert_eq!(
                sgr.color().ok(),
                Some(Color::Default),
                "{row:?} leaks a colour"
            );
        }
    }

    /// Upstream feeds both renders and a trailing `z` to its terminal
    /// emulator and reads the cells; this reads the same colours per unit.
    #[test]
    fn code_block_contains_cjk_fallback_color_in_ruled_and_unboxed_rows() {
        let block = code("zig", CJK_SRC);

        let mut ruled_wide_rune = None;
        paint(&render_code_block(&block, 6, &FX_DARK), |unit, color| {
            if unit == "\u{6f22}" {
                ruled_wide_rune = Some(color);
            }
            if unit == " " || unit == "─" {
                assert_eq!(color, Color::Default, "{unit:?}");
            }
        });
        assert_eq!(ruled_wide_rune, Some(Color::Indexed(245)));

        let mut unboxed_fallback = None;
        paint(&render_code_block(&block, 1, &FX_DARK), |unit, color| {
            if unit == "?" {
                unboxed_fallback = Some(color);
            }
        });
        assert_eq!(unboxed_fallback, Some(Color::Indexed(245)));
    }

    /// `renderEntriesToBytes keeps semantic code as its own assistant entry`
    /// (`transcript_blocks.zig:4936-4962`), the code rows alone.
    #[test]
    fn code_block_rows_keep_the_labelled_rule_and_fit_narrow_screens() {
        let block = code("zig", "  const value = 1;\n");
        let wide = code_block_row_bytes(&block, 80, &FX_DARK);
        assert!(wide.contains("\x1b[2m─ zig ─"));
        assert!(!wide.contains("\x1b[2mzig\x1b[22m\n─"));

        let narrow = code_block_row_bytes(&block, 6, &FX_DARK);
        assert!(!narrow.contains('┌'));
        assert_rows_within(&narrow, 6, "narrow");
    }

    // -----------------------------------------------------------------------
    // Code block: the two traps
    // -----------------------------------------------------------------------

    /// The panel is measured on the raw source: a highlighted block and an
    /// unstyled one of the same source draw the same rules.
    #[test]
    fn code_panel_width_comes_from_the_source_not_the_highlighted_bytes() {
        let source = "const value = 1;";
        let highlighted = render_code_block(&code("zig", source), 80, &FX_DARK);
        let plain = render_code_block(&code("brainfuck", source), 80, &FX_DARK);
        assert!(highlighted.contains("\x1b[38;5;"));
        assert!(!plain.contains("\x1b[38;5;"));
        let closing = |rendered: &str| rows(rendered).rev().nth(1).unwrap().to_owned();
        assert_eq!(closing(&highlighted), closing(&plain));
        assert_eq!(closing(&highlighted).matches('─').count(), source.len());
    }

    /// A wrapped comment re-opens its colour on every continuation row,
    /// after the line's indent, and closes it before the row ends.
    #[test]
    fn code_rows_carry_the_foreground_across_wraps_after_the_indent() {
        let rendered = render_code_block(&code("zig", CJK_SRC), 6, &FX_DARK);
        let body: Vec<&str> = rows(&rendered).skip(1).take(4).collect();
        assert_eq!(
            body,
            [
                " \x1b[38;5;245m//abc\x1b[0m",
                " \x1b[38;5;245mdefgh\x1b[0m",
                " \x1b[38;5;245mijklm\x1b[0m",
                " \x1b[38;5;245mnop漢\x1b[39m",
            ]
        );
    }

    // -----------------------------------------------------------------------
    // Table: upstream's tests (`transcript_blocks.zig:4669-4934`)
    // -----------------------------------------------------------------------

    #[test]
    fn table_reasserts_bold_after_an_inline_strong_header_span() {
        let out = render_table(&table(BOLD_SRC), 80, "");
        assert!(out.contains("\x1b[1mprefix \x1b[1mstrong\x1b[22m\x1b[1m suffix\x1b[22m"));
    }

    /// Every row fits `cols` and the grid's rows are all one width.
    fn expect_grid_lines(out: &str, cols: u16) -> usize {
        let mut grid_width = None;
        let mut count = 0;
        for line in out.trim_end_matches('\n').split('\n') {
            let line_width = width(line);
            assert!(line_width <= usize::from(cols), "{line:?}");
            match grid_width {
                Some(expected) => assert_eq!(line_width, expected, "{line:?}"),
                None => grid_width = Some(line_width),
            }
            count += 1;
        }
        count
    }

    #[test]
    fn table_wraps_long_cells_inside_the_grid_instead_of_stacking_fields() {
        let cols = 100;
        let out = render_table(&table(DECISION_SRC), cols, "");

        assert!(out.starts_with("┌───┬"));
        assert!(!out.contains("Choice: "));
        assert!(!out.contains("#: "));
        // Borders, header, and two rows need seven lines; wrapped cells add more.
        assert!(expect_grid_lines(&out, cols) > 7);
        assert!(out.contains("\n│ 1 │ "));
        assert!(out.contains("\n│   │ "));
        assert!(out.contains("\n│ 8 │ "));
        for word in [
            "unfinished",
            "turn_interrupted{reason:",
            "recovery.asked",
            "boundaries",
            "consequences",
        ] {
            assert!(out.contains(word), "{word}");
        }
    }

    #[test]
    fn table_closes_and_reopens_inline_styles_across_wrapped_cell_lines() {
        let cols = 30;
        let out = render_table(&table(LINK_SRC), cols, "");
        assert!(expect_grid_lines(&out, cols) > 5);

        let inline_code = FX_DARK.inline_code_open.as_bytes();
        for line in out.trim_end_matches('\n').split('\n') {
            let bytes = line.as_bytes();
            let mut style = CellSgr::default();
            let mut hyperlink = None;
            let mut index = 0;
            while index < bytes.len() {
                if bytes[index] == ESC {
                    let end = dw::ansi_sequence_end(bytes, index);
                    track_table_cell_escapes(&bytes[index..end], &mut style, &mut hyperlink);
                    index = end;
                    continue;
                }
                let word_end = bytes[index..]
                    .iter()
                    .position(|&byte| byte == b' ' || byte == ESC)
                    .map_or(bytes.len(), |offset| index + offset);
                let word = &line[index..word_end];
                if ["alpha", "beta", "gamma", "delta"].contains(&word) {
                    assert_eq!(style.fg, Some(inline_code), "{word} in {line:?}");
                }
                if ["project", "documentation", "spaced", "reference"].contains(&word) {
                    assert!(hyperlink.is_some(), "{word} in {line:?}");
                }
                index = word_end.max(index + 1);
            }
            assert!(!style.is_active(), "{line:?}");
            assert!(hyperlink.is_none(), "{line:?}");
        }
    }

    fn texts<'a>(lines: &[TableCellLine<'a>]) -> Vec<&'a [u8]> {
        lines.iter().map(|line| line.text).collect()
    }

    /// The lines of `cell` at `width`, each of them no wider.
    fn cell_lines(cell: &str, width: usize) -> Vec<&str> {
        let lines = wrap_table_cell(cell.as_bytes(), width);
        for line in &lines {
            assert!(line.width <= width, "{cell:?} at {width}");
        }
        let texts = lines.iter().map(|line| std::str::from_utf8(line.text));
        texts.map(|text| text.expect("whole characters")).collect()
    }

    #[test]
    fn wrap_table_cell_breaks_at_the_column_edge_and_never_emits_a_blank_line() {
        let lines = wrap_table_cell(b"A very long header that wraps", 11);
        assert_eq!(
            texts(&lines),
            [&b"A very long"[..], b"header that", b"wraps"]
        );

        // A code span ending in a space breaks after its last word.
        let cell = format!("{}foo \x1b[39m bar", FX_DARK.inline_code_open);
        let lines = wrap_table_cell(cell.as_bytes(), 3);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].close_style);
        assert_eq!(lines[1].text, b"bar");
        assert!(!lines[1].style.is_active());

        // A code span that starts with spaces drops them at the first break and
        // keeps its style on every line.
        let leading = format!("{}  configuration\x1b[39m", FX_DARK.inline_code_open);
        let lines = wrap_table_cell(leading.as_bytes(), 7);
        assert_eq!(texts(&lines), [&b"configu"[..], b"ration\x1b[39m"]);
        for line in &lines {
            assert_eq!(line.style.fg, Some(FX_DARK.inline_code_open.as_bytes()));
        }
        for narrow in 1..17 {
            let lines = wrap_table_cell(leading.as_bytes(), narrow);
            for line in &lines {
                assert!(has_table_cell_text(line.text), "{narrow}: {:?}", line.text);
            }
        }
    }

    #[test]
    fn wrap_table_cell_advances_past_zero_width_units_at_a_break() {
        let lines = wrap_table_cell("foo \u{200B} bar".as_bytes(), 3);
        assert_eq!(texts(&lines), [&b"foo"[..], b"bar"]);

        for cell in [
            "foo \u{FE0F} bar",
            "\u{200B} supercalifragilistic",
            "\u{200E} word and more",
            "a\u{200B} \u{200B} b",
        ] {
            for width in 1..12 {
                let lines = wrap_table_cell(cell.as_bytes(), width);
                for line in &lines {
                    assert!(line.width <= width, "{cell:?} at {width}");
                }
            }
        }
    }

    #[test]
    fn wrap_table_cell_cuts_wide_glyphs_whole_at_the_column_edge() {
        // `wrapTableCell` (`transcript_blocks.zig:1443-1477`) over two-cell
        // glyphs: the CJK fixture's description at the four cells upstream's
        // `table_cjk_14` gives its column (the golden below), and an odd
        // width, where a glyph that would straddle the edge starts the next
        // line rather than leave half of itself behind.
        let lines = wrap_table_cell("長い説明のテキストです".as_bytes(), 4);
        assert_eq!(
            texts(&lines),
            ["長い", "説明", "のテ", "キス", "トで", "す"].map(str::as_bytes)
        );
        let lines = wrap_table_cell("漢字かな".as_bytes(), 5);
        assert_eq!(texts(&lines), ["漢字", "かな"].map(str::as_bytes));
        assert_eq!(
            lines.iter().map(|line| line.width).collect::<Vec<_>>(),
            [4, 4]
        );
        // A space between them is the break, and is on neither line --
        // including the one the width ends on.
        let lines = wrap_table_cell("漢字 かな 漢字".as_bytes(), 5);
        assert_eq!(texts(&lines), ["漢字", "かな", "漢字"].map(str::as_bytes));
        let lines = wrap_table_cell("漢字 かな".as_bytes(), 4);
        assert_eq!(texts(&lines), ["漢字", "かな"].map(str::as_bytes));
    }

    #[test]
    fn wrap_table_cell_ends_a_line_at_its_last_word_when_a_run_of_spaces_is_cut() {
        assert_eq!(cell_lines("aaaa  bbbb", 5), ["aaaa", "bbbb"]);
        assert_eq!(cell_lines("aa  bbbbbb", 7), ["aa", "bbbbbb"]);
    }

    /// fx v0.0.21 (`transcript_blocks.zig:10623-10652@1790ba8e6`).
    #[test]
    fn wrap_table_cell_breaks_a_long_word_after_a_mark_and_keeps_its_punctuation() {
        for (cell, width, lines) in [
            (
                "src/board-agent/app/agent/lib/github-writes.ts",
                16,
                &["src/board-agent/", "app/agent/lib/", "github-writes.ts"][..],
            ),
            (
                "not_planned_or_risky_actions",
                12,
                &["not_planned_", "or_risky_", "actions"],
            ),
            (
                "native-const-prim-arrays,native-cow-clone",
                20,
                &["native-const-prim-", "arrays,native-cow-", "clone"],
            ),
            // A mark that starts the word is no break, and a part wider than
            // the column still breaks inside.
            (
                "/usr/local/share/applications",
                10,
                &["/usr/", "local/", "share/", "applicatio", "ns"],
            ),
            (
                "src/board-agent/github-writes.ts,",
                16,
                &["src/board-agent/", "github-", "writes.ts,"],
            ),
            ("abcdefghijklmnop,", 16, &["abcdefghijklmno", "p,"]),
            ("abcdefghijklmnop).", 16, &["abcdefghijklmno", "p)."]),
            (
                "abcdefghijklmnop, next",
                16,
                &["abcdefghijklmno", "p, next"],
            ),
            (
                "src/board-agent/app/agent/tools/,",
                32,
                &["src/board-agent/app/agent/", "tools/,"],
            ),
            ("ls/,", 3, &["ls", "/,"]),
            ("xxZ;]", 4, &["xx", "Z;]"]),
            ("a-,)", 3, &["a", "-,)"]),
            ("abcdefghijklmno),", 16, &["abcdefghijklmn", "o),"]),
            // Hangul has no marks; what closes the word stays with it.
            ("가나다라마바사.", 14, &["가나다라마바", "사."]),
        ] {
            assert_eq!(cell_lines(cell, width), lines, "{cell:?} at {width}");
        }
        let code = |text: &str| format!("{}{text}", FX_DARK.inline_code_open);
        assert_eq!(
            cell_lines(&code("src/board-agent/github-writes.ts\x1b[39m"), 16),
            [
                code("src/board-agent/").as_str(),
                "github-writes.ts\x1b[39m"
            ]
        );
    }

    #[test]
    fn wrap_table_cell_starts_a_line_at_each_of_the_cells_own_breaks() {
        assert_eq!(cell_lines("one\ntwo three", 5), ["one", "two", "three"]);
        assert_eq!(cell_lines("\na\n\nb\n", 5), ["", "a", "", "b", ""]);
        assert_eq!(cell_lines("", 5), [""]);
    }

    #[test]
    fn wrap_table_cell_resets_a_style_it_cannot_restore_before_the_padding() {
        let lines = wrap_table_cell(b"\x1b[48;5;236mfoo bar\x1b[49m", 3);
        assert_eq!(lines.len(), 2);
        assert!(!lines[1].style.is_active());
        assert!(lines[0].close_style);
    }

    /// fx v0.0.21 (`link_rows.zig:281-307@1790ba8e6`).
    #[test]
    fn a_line_holds_a_link_only_around_a_glyph_it_links() {
        const A: &str = "\x1b]8;id=fx-1;https://example.com/a\x1b\\";
        const B: &str = "\x1b]8;id=fx-2;https://example.com/b\x1b\\";
        const CLOSE: &str = "\x1b]8;;\x1b\\";
        for (text, open, expected) in [
            (format!("ooo{A}"), None, "ooo".to_owned()),
            (format!("{A}aaa{CLOSE}{B}"), None, format!("{A}aaa{CLOSE}")),
            (
                format!("{A}aaa{B}\x1b[1m"),
                None,
                format!("{A}aaa\x1b[1m\x1b[0m{CLOSE}"),
            ),
            (
                format!("ooo{A}\u{200b}{CLOSE}"),
                None,
                "ooo\u{200b}".to_owned(),
            ),
            (format!("{CLOSE}ooo"), None, "ooo".to_owned()),
            (A.to_owned(), None, String::new()),
            (format!("{A}aaa"), None, format!("{A}aaa{CLOSE}")),
            // What the line above left open comes back with its first glyph.
            ("aaa".to_owned(), Some(A), format!("{A}aaa{CLOSE}")),
            (format!("a{CLOSE} b"), Some(A), format!("{A}a{CLOSE} b")),
            (format!("{CLOSE}b"), Some(A), "b".to_owned()),
            (format!("{B}b"), Some(A), format!("{B}b{CLOSE}")),
            (String::new(), Some(A), String::new()),
        ] {
            let mut line = TableCellLine::whole(text.as_bytes());
            line.hyperlink = open.map(str::as_bytes);
            let mut out = Vec::new();
            append_table_cell_line(&mut out, &line, false);
            assert_eq!(into_string(out), expected, "{text:?} after {open:?}");
        }
    }

    // -----------------------------------------------------------------------
    // Table layout: fx v0.0.21's tests (`table_layout.zig:361-560@1790ba8e6`)
    // -----------------------------------------------------------------------

    fn column(natural: usize, word: usize) -> TableColumn {
        TableColumn {
            natural,
            word,
            piece: word,
            ..TableColumn::default()
        }
    }

    fn measured(cell: &str) -> TableColumn {
        let mut column = TableColumn::default();
        column.add_cell(cell.as_bytes(), true);
        column
    }

    #[test]
    fn short_columns_stay_whole_and_longer_text_gets_more_room() {
        let boxed = |columns: &[TableColumn], cols, widths: &[usize]| {
            assert_eq!(
                choose_table_layout(columns, cols),
                TableLayout::Boxed(widths.to_vec()),
                "{cols}"
            );
        };
        let wide = [column(1, 1), column(20, 8), column(30, 9)];
        boxed(&wide, 70, &[1, 20, 30]);

        // Proportional shares are 31 and 58 of the 89 open cells.
        let long = [column(1, 1), column(90, 24), column(170, 14)];
        boxed(&long, 100, &[1, 31, 58]);
        // The proportional share of the second column is below its longest word.
        boxed(&long, 60, &[1, 24, 25]);
        // The frame no longer fits the needs, 1, 16 and 14; two gaps do.
        assert!(matches!(
            choose_table_layout(&long, 40),
            TableLayout::Borderless(_)
        ));
        assert_eq!(choose_table_layout(&long, 34), TableLayout::Cards);

        // An even share is 13, so the first column could settle, but then
        // the others would get 26 cells for needs of 32.
        let needy = [column(13, 4), column(50, 16), column(50, 16)];
        boxed(&needy, 49, &[5, 17, 17]);
    }

    #[test]
    fn a_column_of_paths_keeps_its_longest_up_to_an_even_share() {
        let paths = |natural, word, piece| TableColumn {
            natural,
            word,
            piece,
            body_words: 2,
            long_words: 2,
        };
        let prose = |natural, word, piece| TableColumn {
            natural,
            word,
            piece,
            body_words: 30,
            long_words: 0,
        };
        for (columns, cols, widths) in [
            // The path is wider than the 26-cell share.
            (vec![paths(42, 42, 11), prose(89, 10, 10)], 60, vec![26, 27]),
            // It fits an even share, so it is whole and the prose wraps.
            (
                vec![paths(42, 42, 11), prose(89, 10, 10)],
                100,
                vec![42, 51],
            ),
            (
                vec![paths(42, 42, 11), prose(89, 10, 10)],
                120,
                vec![42, 71],
            ),
            // The prose fits one line beside the longest token.
            (
                vec![paths(60, 30, 10), prose(50, 10, 10)],
                107,
                vec![50, 50],
            ),
            // The cells left over go to the prose, not to the paths.
            (
                vec![paths(102, 44, 3), prose(60, 57, 3), prose(24, 22, 3)],
                39,
                vec![16, 10, 3],
            ),
        ] {
            assert_eq!(
                choose_table_layout(&columns, cols),
                TableLayout::Boxed(widths),
                "{cols}"
            );
        }
    }

    #[test]
    fn a_column_needs_its_widest_unbroken_part() {
        for (cell, piece) in [
            ("Failure Mode (Source-Verified on 48785e1)", 8),
            ("crates/pg-gateway/src/http/pg.rs:290", 9),
            ("src/agent/tools/,", 7),
            ("-v -x /usr", 4),
            ("\x1b[1mこんにちは\x1b[22m", 10),
            ("one\ntwo-three", 5),
            ("   ", 0),
        ] {
            assert_eq!(measured(cell).piece, piece, "{cell:?}");
        }
        assert_eq!(column(40, 1).need(), 3);
        assert_eq!(column(2, 2).need(), 2);
        assert_eq!(column(40, 40).need(), 16);

        let long_words = |cell| measured(cell).long_words;
        assert_eq!(long_words("aaaaaaaaaaaaaaaaaaa"), 0);
        assert_eq!(long_words("\x1b[1maaaaaaaaaaaaaaaaaaaa\x1b[0m"), 1);
        assert_eq!(long_words("表表表表表表表表表表"), 1);
        assert_eq!(measured("a \u{200B} b\nc").body_words, 3);
        assert_eq!(measured("one line\nand another").natural, 11);
    }

    /// The layouts from the widest to the narrowest.
    fn layout_order(layout: &TableLayout) -> usize {
        match layout {
            TableLayout::Boxed(_) => 0,
            TableLayout::Borderless(_) => 1,
            TableLayout::Cards => 2,
        }
    }

    fn random_columns(rng: &mut crate::tui::wrap::corpus::Rng, most: usize) -> Vec<TableColumn> {
        (0..=rng.below(most))
            .map(|_| {
                let natural = 1 + rng.below(90);
                let word = 1 + rng.below(natural);
                TableColumn {
                    natural,
                    word,
                    piece: 1 + rng.below(word),
                    body_words: 1 + rng.below(12),
                    long_words: rng.below(7),
                }
            })
            .collect()
    }

    #[test]
    fn a_grid_fills_the_width_and_gives_every_column_its_need() {
        let mut rng = crate::tui::wrap::corpus::Rng(0x7_ab1e);
        for _ in 0..4000 {
            let columns = random_columns(&mut rng, 12);
            let cols = 1 + rng.below(260);
            let (widths, frame) = match choose_table_layout(&columns, cols) {
                TableLayout::Boxed(widths) => (widths, columns.len() * 3 + 1),
                TableLayout::Borderless(widths) => (widths, columns.len() * 2 - 2),
                TableLayout::Cards => continue,
            };
            for (column, &width) in columns.iter().zip(&widths) {
                assert!(
                    (column.need()..=column.natural).contains(&width),
                    "{columns:?} at {cols}: {widths:?}"
                );
            }
            let natural: usize = columns.iter().map(|column| column.natural).sum();
            assert_eq!(
                widths.iter().sum::<usize>(),
                natural.min(cols - frame),
                "{columns:?} at {cols}"
            );
        }
    }

    #[test]
    fn a_wider_screen_never_gives_a_table_a_narrower_form() {
        let mut rng = crate::tui::wrap::corpus::Rng(0xc015);
        for _ in 0..400 {
            let columns = random_columns(&mut rng, 12);
            let orders: Vec<_> = (1..260)
                .map(|cols| layout_order(&choose_table_layout(&columns, cols)))
                .collect();
            assert!(
                orders.is_sorted_by(|a, b| a >= b),
                "{columns:?}: {orders:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Table: every row of every form
    // -----------------------------------------------------------------------

    #[test]
    fn a_table_keeps_its_frame_while_its_words_fit() {
        let decision = table(DECISION_SRC);
        // The borders take ten cells; `#` needs one, Choice 16, and the
        // consequences 14.
        for cols in 3..=120 {
            let out = render_table(&decision, cols, "");
            assert_eq!(cols >= 41, out.contains('┬'), "{cols}");
            if cols >= 41 {
                expect_grid_lines(&out, cols);
            }
        }
    }

    #[test]
    fn every_line_of_a_table_closes_the_styles_and_links_it_opens() {
        for (fx, parsed) in FX_TABLES.iter().zip(fixture_tables()) {
            for cols in 1..=120 {
                for line in render_table(&parsed, cols, "").lines() {
                    let (mut style, mut link) = (CellSgr::default(), None);
                    track_table_cell_escapes(line.as_bytes(), &mut style, &mut link);
                    assert!(!style.is_active(), "{line:?} of {:?}", fx.source);
                    assert!(link.is_none(), "{line:?} of {:?}", fx.source);
                }
            }
        }
    }

    /// From 24 columns on, a word with no break in it is on one line when it
    /// is no wider than [`WHOLE_WORD_CELLS`]. The one exception is fx's too: a
    /// blank after a `<br>` stands on the line it starts, but no column makes
    /// room for it, so [`BREAK_SRC`]'s ` three` can lose its last letter to
    /// the next line.
    #[test]
    fn a_short_word_is_never_split() {
        let tables = FX_TABLES.iter().zip(fixture_tables());
        for (fx, parsed) in tables.filter(|(fx, _)| fx.source != BREAK_SRC) {
            let cells = parsed.rows.iter().flat_map(|row| &row.cells);
            let words: Vec<String> = cells
                .flat_map(|cell| {
                    let text = plain(cell);
                    let words = text.split_whitespace().map(str::to_owned);
                    words.collect::<Vec<_>>()
                })
                .filter(|word| {
                    width(word) <= WHOLE_WORD_CELLS && !word.contains(['/', '-', '_', ','])
                })
                .collect();
            for cols in 24..=120 {
                let shown = plain(&render_table(&parsed, cols, ""));
                for word in &words {
                    assert!(
                        shown.lines().any(|line| line.contains(word.as_str())),
                        "{word:?} of {:?} at {cols}:\n{shown}",
                        fx.source
                    );
                }
            }
        }
    }

    #[test]
    fn unicode_display_units_stay_whole_in_a_table_of_three_columns() {
        for sequence in [
            "\u{2600}\u{FE0F}",
            "\u{231A}\u{FE0E}",
            "\u{1F44D}\u{1F3FD}",
            "\u{1F1FA}\u{1F1F8}",
            "#\u{FE0F}\u{20E3}",
            "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
            "\u{1F469}\u{200D}\u{1F4BB}",
        ] {
            let source = format!("| S |\n|---|\n| {sequence} |\n");
            let out = render_table(&table(&source), 3, "");
            assert!(out.contains(sequence), "{sequence:?}");
            assert_rows_within(&out, 3, sequence);
        }
    }

    /// The presenter makes none of these; a paint path reads past them.
    #[test]
    fn a_malformed_payload_is_drawn_without_what_it_lacks() {
        let mut ragged = table("| a | b |\n|---|--:|\n| 1 | 2 |\n");
        ragged.alignments.clear();
        let mut empty_rows = ragged.clone();
        for row in &mut empty_rows.rows {
            row.cells.clear();
        }
        let mut no_rows = ragged.clone();
        no_rows.rows.clear();
        for cols in 0..=20 {
            assert!(cols == 0 || render_table(&ragged, cols, "").contains('a'));
            assert_rows_within(&render_table(&empty_rows, cols, ""), cols, "no cells");
            assert_eq!(render_table(&no_rows, cols, ""), "");
            assert_eq!(render_table(&TablePayload::default(), cols, ""), "");
        }
    }

    // -----------------------------------------------------------------------
    // Thematic rule (`transcript_blocks.zig:4557-4590`)
    // -----------------------------------------------------------------------

    #[test]
    fn thematic_rule_fills_the_assistant_width_after_its_gutter() {
        assert_eq!(render_thematic_rule(0, ""), "");
        for cols in [1, 2, 3, 48, 80, 120] {
            let out = render_thematic_rule(cols, "");
            assert!(!out.contains('\n'));
            assert_eq!(width(&out), usize::from(cols));
            assert!(out.ends_with("\x1b[22m"));
            assert_eq!(
                out.matches('─').count(),
                usize::from(cols - gutter_width(cols))
            );
        }
        assert_eq!(render_thematic_rule(1, ""), "\x1b[2m─\x1b[22m");
        assert_eq!(render_thematic_rule(2, ""), " \x1b[2m─\x1b[22m");
        assert_eq!(render_thematic_rule(3, ""), "  \x1b[2m─\x1b[22m");
    }

    // -----------------------------------------------------------------------
    // Gutter
    // -----------------------------------------------------------------------

    #[test]
    fn gutter_is_two_columns_from_three_one_at_two_and_none_below() {
        assert_eq!([0, 1, 2, 3, 4, 80].map(gutter_width), [0, 0, 1, 2, 2, 2]);
    }

    /// Upstream indents a row only when a visible unit comes before any
    /// control byte, so a row that opens with a tab keeps column zero.
    #[test]
    fn structural_rows_skip_blank_and_control_led_rows() {
        assert_eq!(
            prefix_structural_rows(PREFIX_SRC, 2),
            "  a\n\n\tb\n\x1b[2m\x1b[22m\n   c\x1b[0m"
        );
        assert_eq!(prefix_structural_rows(PREFIX_SRC, 0), PREFIX_SRC);
        assert_eq!(prefix_structural_rows("", 2), "");
        let rendered = code_block_row_bytes(&code("zig", SHORT_ZIG), 80, &FX_DARK);
        assert!(rendered.contains("\n\ty = "));
        assert!(rendered.contains("\n      x = "));
    }

    // -----------------------------------------------------------------------
    // Every row fits
    // -----------------------------------------------------------------------

    #[test]
    fn every_row_of_every_block_fits_its_columns() {
        for (language, source) in CODE_CASES {
            let block = code(language, source);
            for theme in [&FX_DARK, &FX_LIGHT] {
                for cols in 0..=120 {
                    assert_rows_within(&render_code_block(&block, cols, theme), cols, source);
                    assert_rows_within(&code_block_row_bytes(&block, cols, theme), cols, source);
                }
            }
        }
        for (fx, parsed) in FX_TABLES.iter().zip(fixture_tables()) {
            for cols in 0..=120 {
                assert_rows_within(&render_table(&parsed, cols, ""), cols, fx.source);
                assert_rows_within(&table_row_bytes(&parsed, cols), cols, fx.source);
            }
        }
        for cols in 0..=120 {
            assert_eq!(width(&render_thematic_rule(cols, "")), usize::from(cols));
        }
    }

    // -----------------------------------------------------------------------
    // Upstream's own bytes
    // -----------------------------------------------------------------------

    /// The payload as the dump spelled it: cells split by 0x1f, rows by 0x1e,
    /// then 0x1d and one letter per column alignment.
    fn cells_dump(table: &TablePayload) -> String {
        let rows: Vec<String> = table
            .rows
            .iter()
            .map(|row| row.cells.join("\u{1f}"))
            .collect();
        let alignments: String = table
            .alignments
            .iter()
            .map(|alignment| match alignment {
                TableColumnAlign::Left => 'l',
                TableColumnAlign::Right => 'r',
                TableColumnAlign::Center => 'c',
            })
            .collect();
        format!("{}\u{1d}{alignments}", rows.join("\u{1e}"))
    }

    /// What this port renders for one named upstream dump case.
    fn fx_case(name: &str) -> String {
        let tables = fixture_tables();
        let [link, decision, align, bold, cjk, ..] = &tables[..] else {
            unreachable!("the first five fixture tables");
        };
        if let Some(which) = name.strip_prefix("cells_") {
            return cells_dump(match which {
                "link" => link,
                "decision" => decision,
                "align" => align,
                "bold" => bold,
                "cjk" => cjk,
                _ => panic!("unknown case {name}"),
            });
        }
        let (stem, cols) = name.rsplit_once('_').expect("case has a width");
        let cols: u16 = cols.parse().expect("width is a number");
        match stem {
            "code_long" => render_code_block(&code("zig", LONG_ZIG), cols, &FX_DARK),
            "code_long_light" => render_code_block(&code("zig", LONG_ZIG), cols, &FX_LIGHT),
            "code_short" => render_code_block(&code("zig", SHORT_ZIG), cols, &FX_DARK),
            "code_diff" => render_code_block(&code("diff", DIFF_SRC), cols, &FX_DARK),
            "code_cjk" => render_code_block(&code("zig", CJK_SRC), cols, &FX_DARK),
            "code_unlabeled" => render_code_block(&code("", UNLABELED_SRC), cols, &FX_DARK),
            "code_empty" => render_code_block(&code("zig", ""), cols, &FX_DARK),
            "rows_code_short" => code_block_row_bytes(&code("zig", SHORT_ZIG), cols, &FX_DARK),
            "rule" => render_thematic_rule(cols, ""),
            "prefix" => prefix_structural_rows(PREFIX_SRC, cols),
            _ => panic!("unknown case {name}"),
        }
    }

    #[test]
    fn matches_upstream_bytes_case_by_case() {
        let mismatches: Vec<String> = FX_GOLDENS
            .iter()
            .filter_map(|&(name, expected)| {
                let got = fx_case(name);
                (got != expected).then(|| format!("{name}\n  fx:   {expected:?}\n  xfx:  {got:?}"))
            })
            .collect();
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    /// The widths upstream renders identically to a case above.
    #[test]
    fn matches_upstream_where_a_wider_screen_changes_nothing() {
        let long = code("zig", LONG_ZIG);
        assert_eq!(
            render_code_block(&long, 120, &FX_DARK),
            fx_case("code_long_80")
        );
        let diff = code("diff", DIFF_SRC);
        assert_eq!(
            render_code_block(&diff, 40, &FX_DARK),
            fx_case("code_diff_80")
        );
    }

    /// FNV-1a 64 over every output in order, each followed by 0xff (a byte
    /// UTF-8 never contains), as the upstream dump hashed them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Fnv {
        hash: u64,
        count: usize,
    }

    impl Fnv {
        fn new() -> Self {
            Self {
                hash: 0xcbf2_9ce4_8422_2325,
                count: 0,
            }
        }

        fn feed(&mut self, bytes: &str) {
            for &byte in bytes.as_bytes().iter().chain(&[0xff]) {
                self.hash ^= u64::from(byte);
                self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
            }
            self.count += 1;
        }
    }

    /// Upstream's hashes over every fixture at every width 0..=120: code
    /// panels and code rows (twelve blocks, dark and light), and the rule.
    const UPSTREAM_SWEEPS: [(&str, u64, usize); 3] = [
        ("code", 0x46fb_06fe_6a79_bf99, 2904),
        ("code_rows", 0xbb3b_b2c9_486b_6137, 2904),
        ("rule", 0x917b_e065_e3f0_a13a, 121),
    ];

    #[test]
    fn matches_upstream_bytes_at_every_width() {
        let mut panels = Fnv::new();
        let mut code_rows = Fnv::new();
        for (language, source) in CODE_CASES {
            let block = code(language, source);
            for theme in [&FX_DARK, &FX_LIGHT] {
                for cols in 0..=120 {
                    panels.feed(&render_code_block(&block, cols, theme));
                    code_rows.feed(&code_block_row_bytes(&block, cols, theme));
                }
            }
        }
        let mut rules = Fnv::new();
        for cols in 0..=120 {
            rules.feed(&render_thematic_rule(cols, ""));
        }
        let got = [panels, code_rows, rules];
        for ((name, hash, count), sweep) in UPSTREAM_SWEEPS.iter().zip(got) {
            assert_eq!(
                (sweep.hash, sweep.count),
                (*hash, *count),
                "{name} differs from upstream"
            );
        }
    }

    /// fx's cells laid out by this renderer are fx's rows, byte for byte.
    #[test]
    fn tables_match_fx_bytes_at_every_width() {
        for fx in &FX_TABLES {
            let table = payload_from_dump(fx.cells);
            let mut tables = Fnv::new();
            for cols in 3..=120 {
                tables.feed(&render_table(&table, cols, ""));
            }
            let mut rows = Fnv::new();
            for cols in 5..=120 {
                // The rules' slot, which fx's own theme leaves empty.
                rows.feed(&table_row_bytes(&table, cols).drawn());
            }
            assert_eq!(tables.hash, fx.table, "table of {:?}", fx.source);
            assert_eq!(rows.hash, fx.rows, "rows of {:?}", fx.source);
        }
    }

    /// This presenter's cells, laid out, read as fx's do.
    #[test]
    fn tables_read_as_fx_draws_them_at_every_width() {
        for (fx, table) in FX_TABLES.iter().zip(fixture_tables()) {
            let mut text = Fnv::new();
            for cols in 0..=120 {
                text.feed(&plain(&render_table(&table, cols, "")));
            }
            assert_eq!(text.hash, fx.plain, "text of {:?}", fx.source);
        }
    }

    #[test]
    fn tables_match_fx_row_by_row() {
        for &(source, cols, expected) in FX_TABLE_ROWS {
            let got = plain(&render_table(&table(source), cols, ""));
            assert_eq!(
                got, expected,
                "{source:?} at {cols}\n{got}\nfx:\n{expected}"
            );
        }
    }

    /// Upstream's output for the named cases, byte for byte.
    const FX_GOLDENS: &[(&str, &str)] = &[
        (
            "code_long_80",
            concat!(
                "\x1b[2m─ zig ─────────────────────────────────────────────────────────────────────────\x1b[22m\n",
                "\x1b[38;5;252mfn\x1b[39m main() \x1b[38;5;252mvoid\x1b[39m {\n",
                "    \x1b[38;5;252mconst\x1b[39m greeting = \x1b[38;5;250m\"hello\"\x1b[39m; \x1b[38;5;245m// greet the world before returning to the caller\x1b[39m\n",
                "\t\x1b[38;5;252mconst\x1b[39m wide = \x1b[38;5;250m\"漢字かな\"\x1b[39m;\n",
                "\n",
                "    \x1b[38;5;252mreturn\x1b[39m;\n",
                "}\n",
                "\x1b[2m───────────────────────────────────────────────────────────────────────────────\x1b[22m\n",
            ),
        ),
        (
            "code_long_40",
            concat!(
                "\x1b[2m─ zig ──────────────────────────────────\x1b[22m\n",
                "\x1b[38;5;252mfn\x1b[39m main() \x1b[38;5;252mvoid\x1b[39m {\n",
                "    \x1b[38;5;252mconst\x1b[39m greeting = \x1b[38;5;250m\"hello\"\x1b[39m; \x1b[38;5;245m// greet t\x1b[0m\n",
                "    \x1b[38;5;245mhe world before returning to the cal\x1b[0m\n",
                "    \x1b[38;5;245mler\x1b[39m\n",
                "\t\x1b[38;5;252mconst\x1b[39m wide = \x1b[38;5;250m\"漢字かな\"\x1b[39m;\n",
                "\n",
                "    \x1b[38;5;252mreturn\x1b[39m;\n",
                "}\n",
                "\x1b[2m────────────────────────────────────────\x1b[22m\n",
            ),
        ),
        (
            "code_long_light_80",
            concat!(
                "\x1b[2m─ zig ─────────────────────────────────────────────────────────────────────────\x1b[22m\n",
                "\x1b[38;5;238mfn\x1b[39m main() \x1b[38;5;238mvoid\x1b[39m {\n",
                "    \x1b[38;5;238mconst\x1b[39m greeting = \x1b[38;5;241m\"hello\"\x1b[39m; \x1b[38;5;243m// greet the world before returning to the caller\x1b[39m\n",
                "\t\x1b[38;5;238mconst\x1b[39m wide = \x1b[38;5;241m\"漢字かな\"\x1b[39m;\n",
                "\n",
                "    \x1b[38;5;238mreturn\x1b[39m;\n",
                "}\n",
                "\x1b[2m───────────────────────────────────────────────────────────────────────────────\x1b[22m\n",
            ),
        ),
        (
            "code_short_1",
            concat!(
                "\x1b[38;5;252mf\x1b[0m\n",
                "\x1b[38;5;252mn\x1b[39m\n",
                " \n",
                "f\n",
                "(\n",
                ")\n",
                " \x1b[38;5;252m\x1b[0m\n",
                "\x1b[38;5;252mv\x1b[0m\n",
                "\x1b[38;5;252mo\x1b[0m\n",
                "\x1b[38;5;252mi\x1b[0m\n",
                "\x1b[38;5;252md\x1b[39m\n",
                " \n",
                "{\n",
                " \n",
                " \n",
                " \n",
                " \n",
                "x\n",
                " \n",
                "=\n",
                " \x1b[38;5;250m\x1b[0m\n",
                "\x1b[38;5;250m\"\x1b[0m\n",
                "\x1b[38;5;250ma\x1b[0m\n",
                "\x1b[38;5;250mb\x1b[0m\n",
                "\x1b[38;5;250m\"\x1b[39m\n",
                ";\n",
                " \x1b[38;5;245m\x1b[0m\n",
                "\x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245m \x1b[0m\n",
                "\x1b[38;5;245mn\x1b[0m\n",
                "\x1b[38;5;245mo\x1b[0m\n",
                "\x1b[38;5;245mt\x1b[0m\n",
                "\x1b[38;5;245me\x1b[39m\n",
                "\ty\n",
                "\t \n",
                "\t=\n",
                "\t \x1b[38;5;250m\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m?\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[39m\n",
                "\t;\n",
                "}\n",
            ),
        ),
        (
            "code_short_2",
            concat!(
                "\x1b[38;5;252mfn\x1b[39m\n",
                " f\n",
                "()\n",
                " \x1b[38;5;252mv\x1b[0m\n",
                "\x1b[38;5;252moi\x1b[0m\n",
                "\x1b[38;5;252md\x1b[39m \n",
                "{\n",
                "  \n",
                "  \n",
                "x \n",
                "= \x1b[38;5;250m\x1b[0m\n",
                "\x1b[38;5;250m\"a\x1b[0m\n",
                "\x1b[38;5;250mb\"\x1b[39m\n",
                "; \x1b[38;5;245m\x1b[0m\n",
                "\x1b[38;5;245m//\x1b[0m\n",
                "\x1b[38;5;245m n\x1b[0m\n",
                "\x1b[38;5;245mot\x1b[0m\n",
                "\x1b[38;5;245me\x1b[39m\n",
                "\ty \n",
                "\t= \x1b[38;5;250m\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m漢\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[39m;\n",
                "}\n",
            ),
        ),
        (
            "code_short_3",
            concat!(
                "\x1b[38;5;252mfn\x1b[39m \n",
                "f()\n",
                " \x1b[38;5;252mvo\x1b[0m\n",
                "\x1b[38;5;252mid\x1b[39m \n",
                "{\n",
                "   \n",
                " x \n",
                "= \x1b[38;5;250m\"\x1b[0m\n",
                "\x1b[38;5;250mab\"\x1b[39m\n",
                "; \x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245m/ n\x1b[0m\n",
                "\x1b[38;5;245mote\x1b[39m\n",
                "\ty =\n",
                "\t \x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m漢\"\x1b[39m\n",
                "\t;\n",
                "}\n",
            ),
        ),
        (
            "code_short_4",
            concat!(
                "\x1b[38;5;252mfn\x1b[39m f\n",
                "() \x1b[38;5;252mv\x1b[0m\n",
                "\x1b[38;5;252moid\x1b[39m \n",
                "{\n",
                "    \n",
                "x = \x1b[38;5;250m\x1b[0m\n",
                "\x1b[38;5;250m\"ab\"\x1b[39m\n",
                "; \x1b[38;5;245m//\x1b[0m\n",
                "\x1b[38;5;245m not\x1b[0m\n",
                "\x1b[38;5;245me\x1b[39m\n",
                "\ty = \x1b[38;5;250m\x1b[0m\n",
                "\t\x1b[38;5;250m\"漢\"\x1b[39m\n",
                "\t;\n",
                "}\n",
            ),
        ),
        (
            "code_short_5",
            concat!(
                "\x1b[38;5;252mfn\x1b[39m f(\n",
                ") \x1b[38;5;252mvoi\x1b[0m\n",
                "\x1b[38;5;252md\x1b[39m {\n",
                "    x\n",
                "     \n",
                "    =\n",
                "     \x1b[38;5;250m\x1b[0m\n",
                "    \x1b[38;5;250m\"\x1b[0m\n",
                "    \x1b[38;5;250ma\x1b[0m\n",
                "    \x1b[38;5;250mb\x1b[0m\n",
                "    \x1b[38;5;250m\"\x1b[39m\n",
                "    ;\n",
                "     \x1b[38;5;245m\x1b[0m\n",
                "    \x1b[38;5;245m/\x1b[0m\n",
                "    \x1b[38;5;245m/\x1b[0m\n",
                "    \x1b[38;5;245m \x1b[0m\n",
                "    \x1b[38;5;245mn\x1b[0m\n",
                "    \x1b[38;5;245mo\x1b[0m\n",
                "    \x1b[38;5;245mt\x1b[0m\n",
                "    \x1b[38;5;245me\x1b[39m\n",
                "\ty = \x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m漢\"\x1b[39m;\n",
                "}\n",
            ),
        ),
        (
            "code_short_6",
            concat!(
                "\x1b[2m─ zi ─\x1b[22m\n",
                "\x1b[38;5;252mfn\x1b[39m f()\n",
                " \x1b[38;5;252mvoid\x1b[39m \n",
                "{\n",
                "    x \n",
                "    = \x1b[38;5;250m\x1b[0m\n",
                "    \x1b[38;5;250m\"a\x1b[0m\n",
                "    \x1b[38;5;250mb\"\x1b[39m\n",
                "    ; \x1b[38;5;245m\x1b[0m\n",
                "    \x1b[38;5;245m//\x1b[0m\n",
                "    \x1b[38;5;245m n\x1b[0m\n",
                "    \x1b[38;5;245mot\x1b[0m\n",
                "    \x1b[38;5;245me\x1b[39m\n",
                "\ty = \x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m漢\"\x1b[39m;\n",
                "}\n",
                "\x1b[2m──────\x1b[22m\n",
            ),
        ),
        (
            "code_short_7",
            concat!(
                "\x1b[2m─ zig ─\x1b[22m\n",
                "\x1b[38;5;252mfn\x1b[39m f() \x1b[38;5;252m\x1b[0m\n",
                "\x1b[38;5;252mvoid\x1b[39m {\n",
                "    x =\n",
                "     \x1b[38;5;250m\"a\x1b[0m\n",
                "    \x1b[38;5;250mb\"\x1b[39m;\n",
                "     \x1b[38;5;245m//\x1b[0m\n",
                "    \x1b[38;5;245m no\x1b[0m\n",
                "    \x1b[38;5;245mte\x1b[39m\n",
                "\ty = \x1b[38;5;250m\"漢\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[39m;\n",
                "}\n",
                "\x1b[2m───────\x1b[22m\n",
            ),
        ),
        (
            "code_short_8",
            concat!(
                "\x1b[2m─ zig ──\x1b[22m\n",
                "\x1b[38;5;252mfn\x1b[39m f() \x1b[38;5;252mv\x1b[0m\n",
                "\x1b[38;5;252moid\x1b[39m {\n",
                "    x = \x1b[38;5;250m\x1b[0m\n",
                "    \x1b[38;5;250m\"ab\"\x1b[39m\n",
                "    ; \x1b[38;5;245m//\x1b[0m\n",
                "    \x1b[38;5;245m not\x1b[0m\n",
                "    \x1b[38;5;245me\x1b[39m\n",
                "\ty = \x1b[38;5;250m\"漢\"\x1b[39m\n",
                "\t;\n",
                "}\n",
                "\x1b[2m────────\x1b[22m\n",
            ),
        ),
        (
            "code_diff_80",
            concat!(
                "\x1b[2m─ diff ───────────\x1b[22m\n",
                "\x1b[38;5;245mdiff --git a/x b/x\x1b[39m\n",
                "\x1b[38;5;245mindex 1..2 100644\x1b[39m\n",
                "\x1b[38;5;245m--- a/x\x1b[39m\n",
                "\x1b[38;5;245m+++ b/x\x1b[39m\n",
                "\x1b[38;5;252m@@ -1,2 +1,2 @@\x1b[39m\n",
                "-old line\x1b[39m\n",
                "+new line\x1b[39m\n",
                " context\n",
                "\x1b[2m──────────────────\x1b[22m\n",
            ),
        ),
        (
            "code_diff_5",
            concat!(
                "\x1b[38;5;245mdiff \x1b[0m\n",
                "\x1b[38;5;245m--git\x1b[0m\n",
                "\x1b[38;5;245m a/x \x1b[0m\n",
                "\x1b[38;5;245mb/x\x1b[39m\n",
                "\x1b[38;5;245mindex\x1b[0m\n",
                "\x1b[38;5;245m 1..2\x1b[0m\n",
                "\x1b[38;5;245m 1006\x1b[0m\n",
                "\x1b[38;5;245m44\x1b[39m\n",
                "\x1b[38;5;245m--- a\x1b[0m\n",
                "\x1b[38;5;245m/x\x1b[39m\n",
                "\x1b[38;5;245m+++ b\x1b[0m\n",
                "\x1b[38;5;245m/x\x1b[39m\n",
                "\x1b[38;5;252m@@ -1\x1b[0m\n",
                "\x1b[38;5;252m,2 +1\x1b[0m\n",
                "\x1b[38;5;252m,2 @@\x1b[39m\n",
                "-old \n",
                "line\x1b[39m\n",
                "+new \n",
                "line\x1b[39m\n",
                " cont\n",
                " ext\n",
            ),
        ),
        (
            "code_cjk_6",
            concat!(
                "\x1b[2m─ zi ─\x1b[22m\n",
                " \x1b[38;5;245m//abc\x1b[0m\n",
                " \x1b[38;5;245mdefgh\x1b[0m\n",
                " \x1b[38;5;245mijklm\x1b[0m\n",
                " \x1b[38;5;245mnop漢\x1b[39m\n",
                "\x1b[2m──────\x1b[22m\n",
            ),
        ),
        (
            "code_cjk_1",
            concat!(
                " \x1b[38;5;245m\x1b[0m\n",
                "\x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245ma\x1b[0m\n",
                "\x1b[38;5;245mb\x1b[0m\n",
                "\x1b[38;5;245mc\x1b[0m\n",
                "\x1b[38;5;245md\x1b[0m\n",
                "\x1b[38;5;245me\x1b[0m\n",
                "\x1b[38;5;245mf\x1b[0m\n",
                "\x1b[38;5;245mg\x1b[0m\n",
                "\x1b[38;5;245mh\x1b[0m\n",
                "\x1b[38;5;245mi\x1b[0m\n",
                "\x1b[38;5;245mj\x1b[0m\n",
                "\x1b[38;5;245mk\x1b[0m\n",
                "\x1b[38;5;245ml\x1b[0m\n",
                "\x1b[38;5;245mm\x1b[0m\n",
                "\x1b[38;5;245mn\x1b[0m\n",
                "\x1b[38;5;245mo\x1b[0m\n",
                "\x1b[38;5;245mp\x1b[0m\n",
                "\x1b[38;5;245m?\x1b[0m\n",
            ),
        ),
        (
            "code_cjk_7",
            concat!(
                "\x1b[2m─ zig ─\x1b[22m\n",
                " \x1b[38;5;245m//abcd\x1b[0m\n",
                " \x1b[38;5;245mefghij\x1b[0m\n",
                " \x1b[38;5;245mklmnop\x1b[0m\n",
                " \x1b[38;5;245m漢\x1b[39m\n",
                "\x1b[2m───────\x1b[22m\n",
            ),
        ),
        (
            "code_unlabeled_80",
            concat!(
                "\x1b[2m───────────────\x1b[22m\n",
                "plain words\n",
                "  indented line\n",
                "\x1b[2m───────────────\x1b[22m\n",
            ),
        ),
        (
            "code_unlabeled_3",
            concat!(
                "pla\n",
                "in \n",
                "wor\n",
                "ds\n",
                "  i\n",
                "  n\n",
                "  d\n",
                "  e\n",
                "  n\n",
                "  t\n",
                "  e\n",
                "  d\n",
                "   \n",
                "  l\n",
                "  i\n",
                "  n\n",
                "  e\n",
            ),
        ),
        (
            "code_empty_80",
            concat!(
                "\x1b[2m─ zig ─\x1b[22m\n",
                "\n",
                "\x1b[2m───────\x1b[22m\n",
            ),
        ),
        (
            "rows_code_short_80",
            concat!(
                "  \x1b[2m─ zig ───────────────\x1b[22m\n",
                "  \x1b[38;5;252mfn\x1b[39m f() \x1b[38;5;252mvoid\x1b[39m {\n",
                "      x = \x1b[38;5;250m\"ab\"\x1b[39m; \x1b[38;5;245m// note\x1b[39m\n",
                "\ty = \x1b[38;5;250m\"漢\"\x1b[39m;\n",
                "  }\n",
                "  \x1b[2m─────────────────────\x1b[22m\n",
            ),
        ),
        (
            "rows_code_short_10",
            concat!(
                "  \x1b[2m─ zig ──\x1b[22m\n",
                "  \x1b[38;5;252mfn\x1b[39m f() \x1b[38;5;252mv\x1b[0m\n",
                "  \x1b[38;5;252moid\x1b[39m {\n",
                "      x = \x1b[38;5;250m\x1b[0m\n",
                "      \x1b[38;5;250m\"ab\"\x1b[39m\n",
                "      ; \x1b[38;5;245m//\x1b[0m\n",
                "      \x1b[38;5;245m not\x1b[0m\n",
                "      \x1b[38;5;245me\x1b[39m\n",
                "\ty = \x1b[38;5;250m\"漢\"\x1b[39m\n",
                "\t;\n",
                "  }\n",
                "  \x1b[2m────────\x1b[22m\n",
            ),
        ),
        (
            "rows_code_short_3",
            concat!(
                "  \x1b[38;5;252mf\x1b[0m\n",
                "  \x1b[38;5;252mn\x1b[39m\n",
                "   \n",
                "  f\n",
                "  (\n",
                "  )\n",
                "   \x1b[38;5;252m\x1b[0m\n",
                "  \x1b[38;5;252mv\x1b[0m\n",
                "  \x1b[38;5;252mo\x1b[0m\n",
                "  \x1b[38;5;252mi\x1b[0m\n",
                "  \x1b[38;5;252md\x1b[39m\n",
                "   \n",
                "  {\n",
                "   \n",
                "   \n",
                "   \n",
                "   \n",
                "  x\n",
                "   \n",
                "  =\n",
                "   \x1b[38;5;250m\x1b[0m\n",
                "  \x1b[38;5;250m\"\x1b[0m\n",
                "  \x1b[38;5;250ma\x1b[0m\n",
                "  \x1b[38;5;250mb\x1b[0m\n",
                "  \x1b[38;5;250m\"\x1b[39m\n",
                "  ;\n",
                "   \x1b[38;5;245m\x1b[0m\n",
                "  \x1b[38;5;245m/\x1b[0m\n",
                "  \x1b[38;5;245m/\x1b[0m\n",
                "  \x1b[38;5;245m \x1b[0m\n",
                "  \x1b[38;5;245mn\x1b[0m\n",
                "  \x1b[38;5;245mo\x1b[0m\n",
                "  \x1b[38;5;245mt\x1b[0m\n",
                "  \x1b[38;5;245me\x1b[39m\n",
                "\ty\n",
                "\t \n",
                "\t=\n",
                "\t \x1b[38;5;250m\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m?\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[39m\n",
                "\t;\n",
                "  }\n",
            ),
        ),
        (
            "rows_code_short_2",
            concat!(
                " \x1b[38;5;252mf\x1b[0m\n",
                " \x1b[38;5;252mn\x1b[39m\n",
                "  \n",
                " f\n",
                " (\n",
                " )\n",
                "  \x1b[38;5;252m\x1b[0m\n",
                " \x1b[38;5;252mv\x1b[0m\n",
                " \x1b[38;5;252mo\x1b[0m\n",
                " \x1b[38;5;252mi\x1b[0m\n",
                " \x1b[38;5;252md\x1b[39m\n",
                "  \n",
                " {\n",
                "  \n",
                "  \n",
                "  \n",
                "  \n",
                " x\n",
                "  \n",
                " =\n",
                "  \x1b[38;5;250m\x1b[0m\n",
                " \x1b[38;5;250m\"\x1b[0m\n",
                " \x1b[38;5;250ma\x1b[0m\n",
                " \x1b[38;5;250mb\x1b[0m\n",
                " \x1b[38;5;250m\"\x1b[39m\n",
                " ;\n",
                "  \x1b[38;5;245m\x1b[0m\n",
                " \x1b[38;5;245m/\x1b[0m\n",
                " \x1b[38;5;245m/\x1b[0m\n",
                " \x1b[38;5;245m \x1b[0m\n",
                " \x1b[38;5;245mn\x1b[0m\n",
                " \x1b[38;5;245mo\x1b[0m\n",
                " \x1b[38;5;245mt\x1b[0m\n",
                " \x1b[38;5;245me\x1b[39m\n",
                "\ty\n",
                "\t \n",
                "\t=\n",
                "\t \x1b[38;5;250m\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m?\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[39m\n",
                "\t;\n",
                " }\n",
            ),
        ),
        (
            "rows_code_short_1",
            concat!(
                "\x1b[38;5;252mf\x1b[0m\n",
                "\x1b[38;5;252mn\x1b[39m\n",
                " \n",
                "f\n",
                "(\n",
                ")\n",
                " \x1b[38;5;252m\x1b[0m\n",
                "\x1b[38;5;252mv\x1b[0m\n",
                "\x1b[38;5;252mo\x1b[0m\n",
                "\x1b[38;5;252mi\x1b[0m\n",
                "\x1b[38;5;252md\x1b[39m\n",
                " \n",
                "{\n",
                " \n",
                " \n",
                " \n",
                " \n",
                "x\n",
                " \n",
                "=\n",
                " \x1b[38;5;250m\x1b[0m\n",
                "\x1b[38;5;250m\"\x1b[0m\n",
                "\x1b[38;5;250ma\x1b[0m\n",
                "\x1b[38;5;250mb\x1b[0m\n",
                "\x1b[38;5;250m\"\x1b[39m\n",
                ";\n",
                " \x1b[38;5;245m\x1b[0m\n",
                "\x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245m/\x1b[0m\n",
                "\x1b[38;5;245m \x1b[0m\n",
                "\x1b[38;5;245mn\x1b[0m\n",
                "\x1b[38;5;245mo\x1b[0m\n",
                "\x1b[38;5;245mt\x1b[0m\n",
                "\x1b[38;5;245me\x1b[39m\n",
                "\ty\n",
                "\t \n",
                "\t=\n",
                "\t \x1b[38;5;250m\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[0m\n",
                "\t\x1b[38;5;250m?\x1b[0m\n",
                "\t\x1b[38;5;250m\"\x1b[39m\n",
                "\t;\n",
                "}\n",
            ),
        ),
        ("rule_0", ""),
        ("rule_1", "\x1b[2m─\x1b[22m"),
        ("rule_2", " \x1b[2m─\x1b[22m"),
        ("rule_3", "  \x1b[2m─\x1b[22m"),
        ("rule_80", "  \x1b[2m──────────────────────────────────────────────────────────────────────────────\x1b[22m"),
        (
            "prefix_0",
            concat!(
                "a\n",
                "\n",
                "\tb\n",
                "\x1b[2m\x1b[22m\n",
                " c\x1b[0m",
            ),
        ),
        (
            "prefix_1",
            concat!(
                " a\n",
                "\n",
                "\tb\n",
                "\x1b[2m\x1b[22m\n",
                "  c\x1b[0m",
            ),
        ),
        (
            "prefix_2",
            concat!(
                "  a\n",
                "\n",
                "\tb\n",
                "\x1b[2m\x1b[22m\n",
                "   c\x1b[0m",
            ),
        ),
        ("cells_link", "Name\u{1f}Notes\u{1e}api\u{1f}see \x1b[38;5;255malpha beta gamma delta\x1b[39m and \x1b]8;id=fx-1;https://example.com/docs\x1b\\\x1b[38;5;75m\x1b[4mthe project documentation\x1b[24m\x1b[39m\x1b]8;;\x1b\\ or \x1b]8;id=fx-2;https://example.com/a b\x1b\\\x1b[38;5;75m\x1b[4mspaced reference\x1b[24m\x1b[39m\x1b]8;;\x1b\\ now\u{1d}ll"),
        ("cells_decision", "#\u{1f}Choice\u{1f}Direct consequences\u{1e}1\u{1f}\x1b[1mChange:\x1b[22m on reopen, an unfinished turn gets \x1b[38;5;255mturn_interrupted{reason: crash}\x1b[39m; it's never cut\u{1f}\x1b[38;5;255mrecovery.json\x1b[39m and \x1b[38;5;255mrecovery.asked\x1b[39m go away. The adapter handles a turn that ends in a tool call with no result\u{1e}8\u{1f}\x1b[1mKeep:\x1b[22m forks start only at turn boundaries (or turn 0)\u{1f}Mid-turn forks deferred\u{1d}lll"),
        ("cells_align", "Name\u{1f}Count\u{1f}Mid\u{1e}api\u{1f}7\u{1f}x\u{1e}web service\u{1f}12345\u{1f}yy\u{1d}lrc"),
        ("cells_bold", "prefix \x1b[1mstrong\x1b[22m suffix\u{1e}value\u{1d}l"),
        ("cells_cjk", "名前\u{1f}説明\u{1e}漢字\u{1f}長い説明のテキストです\u{1d}ll"),
    ];

    /// Every table fixture as fx v0.0.21 lays it out (see the module's note).
    const FX_TABLES: [FxTable; 16] = [
        FxTable {
            source: LINK_SRC,
            cells: "Name\x1fNotes\x1eapi\x1fsee \x1b[38;5;00255malpha beta gamma delta\x1b[39m and \x1b]8;id=fx-1;https://example.com/docs\x1b\\\x1b[4m\x1b[38;5;75mthe project documentation\x1b[39m\x1b[24m\x1b]8;;\x1b\\ or \x1b]8;id=fx-2;https://example.com/a b\x1b\\\x1b[4m\x1b[38;5;75mspaced reference\x1b[39m\x1b[24m\x1b]8;;\x1b\\ now\x1dll",
            table: 0xb1120e6052138aa6,
            rows: 0x7aef0ff376080092,
            plain: 0x4e554852f03b074a,
        },
        FxTable {
            source: DECISION_SRC,
            cells: "#\x1fChoice\x1fDirect consequences\x1e1\x1f\x1b[1mChange:\x1b[22m on reopen, an unfinished turn gets \x1b[38;5;00255mturn_interrupted{reason: crash}\x1b[39m; it's never cut\x1f\x1b[38;5;00255mrecovery.json\x1b[39m and \x1b[38;5;00255mrecovery.asked\x1b[39m go away. The adapter handles a turn that ends in a tool call with no result\x1e8\x1f\x1b[1mKeep:\x1b[22m forks start only at turn boundaries (or turn 0)\x1fMid-turn forks deferred\x1dlll",
            table: 0x955539f91b38c43b,
            rows: 0xdab54e953d6a577f,
            plain: 0xcfa46e1163ca6290,
        },
        FxTable {
            source: ALIGN_SRC,
            cells: "Name\x1fCount\x1fMid\x1eapi\x1f7\x1fx\x1eweb service\x1f12345\x1fyy\x1dlrc",
            table: 0xa7e3bb2a70f8585b,
            rows: 0xc8d63d1fe20811e3,
            plain: 0xb109fc478d774e30,
        },
        FxTable {
            source: BOLD_SRC,
            cells: "prefix strong suffix\x1evalue\x1dl",
            table: 0x09459b36e05e4d89,
            rows: 0xfb7f3b7f9c32821f,
            plain: 0xfad83df6b5ff59a8,
        },
        FxTable {
            source: CJK_TABLE_SRC,
            cells: "名前\x1f説明\x1e漢字\x1f長い説明のテキストです\x1dll",
            table: 0x4ff5460dc9949ef3,
            rows: 0x97eb59cb6394af3b,
            plain: 0x0747e708206481ec,
        },
        FxTable {
            source: RAGGED_SRC,
            cells: "Name\x1fNotes\x1ea\x1f\x1b[38;5;00255mfoo bar\x1b[39m x\x1eb\x1dll",
            table: 0xe3e0190f6b678e73,
            rows: 0x3dd2f16562aff92b,
            plain: 0xdfb34ee056e12a6a,
        },
        FxTable {
            source: ZWJ_SRC,
            cells: "S\x1e👩\u{200D}💻\x1dl",
            table: 0xa9083fbb6eb5dfb1,
            rows: 0x76eb34ff44827181,
            plain: 0x87f1157a6fedd34a,
        },
        FxTable {
            source: HEADER_ONLY_SRC,
            cells: "Only\x1dl",
            table: 0x15dd30dfd54b3078,
            rows: 0xb97d2c499c62c020,
            plain: 0xf5b744cf20520052,
        },
        FxTable {
            source: PATH_SRC,
            cells: "File\x1fWhat changes there\x1e\x1b[38;5;00255mcrates/session/src/store/fork_point.rs\x1b[39m\x1fThe fork keeps the history up to the prompt that was picked, and nothing after it\x1e\x1b[38;5;00255mdocs/guides/moving-a-session.md\x1b[39m\x1fOne paragraph about folders\x1dll",
            table: 0xf9cea99a77f2a476,
            rows: 0x6c00c7487976e16c,
            plain: 0xaf5becdbc900a08c,
        },
        FxTable {
            source: KOREAN_SRC,
            cells: "번호\x1f항목\x1f설명\x1f담당\x1f상태\x1e1\x1f로그인 흐름\x1f토큰이 만료되면 \x1b[1m다시 로그인\x1b[22m을 묻고, 입력하던 글은 그대로 둔다.\x1f지원팀\x1f완료\x1e12\x1f표 그리기\x1f좁은 화면에서는 \x1b[38;5;00255msrc/tui/blocks.rs\x1b[39m가 카드로 바꾼다\x1f화면팀\x1f진행 중\x1drlllc",
            table: 0x0a34735b173400da,
            rows: 0xd9d6d710a6948f42,
            plain: 0x8442ca8c6f07a20e,
        },
        FxTable {
            source: NARROW_SRC,
            cells: "Day\x1fLow\x1fHigh\x1fWind\x1fRain\x1fSun\x1fMoon\x1eMon\x1f11\x1f19\x1f4\x1f0\x1fyes\x1fnew\x1eTue\x1f9\x1f17\x1f12\x1f3\x1fno\x1fnew\x1dlrrrrcc",
            table: 0x90d3880dd034d115,
            rows: 0x3194b14232aedee9,
            plain: 0x544f4139da843338,
        },
        FxTable {
            source: BREAK_SRC,
            cells: "Step\nname\x1fResult\x1eone\ntwo \n three\x1f\x1b[1mbold\x1b[22m\n\x1b[1mstill bold\x1b[22m and \x1b[38;5;00255ma<br>b\x1b[39m\x1e<br> stays\x1f\nafter an empty line\n\nend\x1dll",
            table: 0x0655bba4ce844d29,
            rows: 0xbad43234e9a424bf,
            plain: 0x0dbe8149a6a160e0,
        },
        FxTable {
            source: TOKEN_SRC,
            cells: "Key\x1fMeaning\x1erelease-candidate_build-number,\x1f/usr/local/share/applications (default).\x1e-v\x1finternationalization-of-everything!?\x1esupercalifragilisticexpialidocious...\x1f0123456789abcdef0123456789abcdef\x1dll",
            table: 0x30d4909ef5625946,
            rows: 0xa3b2d63fe8a5d3a2,
            plain: 0x336c639a4d24ae2a,
        },
        FxTable {
            source: TWO_LINKS_SRC,
            cells: "\x1b]8;id=fx-3;https://example.com/guide\x1b\\\x1b[4m\x1b[38;5;75mGuide to the settings\x1b[39m\x1b[24m\x1b]8;;\x1b\\\x1b[1m\x1fWhere\x1e\x1b]8;id=fx-4;https://example.com/one\x1b\\\x1b[4m\x1b[38;5;75mfirst link\x1b[39m\x1b[24m\x1b]8;;\x1b\\ \x1b]8;id=fx-5;https://example.com/two\x1b\\\x1b[4m\x1b[38;5;75msecond link\x1b[39m\x1b[24m\x1b]8;;\x1b\\\x1f\x1b]8;id=fx-6;https://example.com/ko\x1b\\\x1b[4m\x1b[38;5;75m가나다 라마바사\x1b[39m\x1b[24m\x1b]8;;\x1b\\ 끝\x1dll",
            table: 0x2dc0b11bbf6bb116,
            rows: 0xe34e3dc1b96367c6,
            plain: 0xe728331dc1f7502d,
        },
        FxTable {
            source: TWO_HEADERS_SRC,
            cells: "First header\x1fSecond \x1b]8;id=fx-7;https://example.com/h\x1b\\\x1b[4m\x1b[38;5;75mheader\x1b[39m\x1b[24m\x1b]8;;\x1b\\\x1b[1m\x1dll",
            table: 0xfbed2566773f4140,
            rows: 0x2b8b7a0a61329670,
            plain: 0xf5e813d707f854d8,
        },
        FxTable {
            source: TAB_SRC,
            cells: "a\tb\x1fc\x1eone\t\ttwo words\x1fthree\x1dll",
            table: 0x4cf0124a3e7983bb,
            rows: 0x78ac19b907a1b3db,
            plain: 0x493d827c8eea0bf2,
        },
    ];

    /// What the reader sees of some of them, row for row.
    const FX_TABLE_ROWS: &[(&str, u16, &str)] = &[
        (
            DECISION_SRC,
            80,
            concat!(
                "┌───┬─────────────────────────────────┬────────────────────────────────────────┐\n",
                "│ # │ Choice                          │ Direct consequences                    │\n",
                "├───┼─────────────────────────────────┼────────────────────────────────────────┤\n",
                "│ 1 │ Change: on reopen, an           │ recovery.json and recovery.asked go    │\n",
                "│   │ unfinished turn gets            │ away. The adapter handles a turn that  │\n",
                "│   │ turn_interrupted{reason:        │ ends in a tool call with no result     │\n",
                "│   │ crash}; it's never cut          │                                        │\n",
                "├───┼─────────────────────────────────┼────────────────────────────────────────┤\n",
                "│ 8 │ Keep: forks start only at turn  │ Mid-turn forks deferred                │\n",
                "│   │ boundaries (or turn 0)          │                                        │\n",
                "└───┴─────────────────────────────────┴────────────────────────────────────────┘\n",
            ),
        ),
        (
            DECISION_SRC,
            40,
            concat!(
                "#  Choice             Direct\n",
                "                      consequences\n",
                "─  ─────────────────  ──────────────────\n",
                "1  Change: on         recovery.json and\n",
                "   reopen, an         recovery.asked go\n",
                "   unfinished turn    away. The adapter\n",
                "   gets               handles a turn\n",
                "   turn_              that ends in a\n",
                "   interrupted{reaso  tool call with no\n",
                "   n: crash}; it's    result\n",
                "   never cut          \n",
                "\n",
                "8  Keep: forks start  Mid-turn forks\n",
                "   only at turn       deferred\n",
                "   boundaries (or     \n",
                "   turn 0)            \n",
            ),
        ),
        (
            DECISION_SRC,
            16,
            concat!(
                "#: 1\n",
                "Choice\n",
                "  Change: on\n",
                "  reopen, an\n",
                "  unfinished\n",
                "  turn gets\n",
                "  turn_\n",
                "  interrupted{re\n",
                "  ason: crash};\n",
                "  it's never cut\n",
                "Direct\n",
                "consequences\n",
                "  recovery.json\n",
                "  and\n",
                "  recovery.asked\n",
                "  go away. The\n",
                "  adapter\n",
                "  handles a turn\n",
                "  that ends in a\n",
                "  tool call with\n",
                "  no result\n",
                "────────────────\n",
                "#: 8\n",
                "Choice\n",
                "  Keep: forks\n",
                "  start only at\n",
                "  turn\n",
                "  boundaries (or\n",
                "  turn 0)\n",
                "Direct\n",
                "consequences\n",
                "  Mid-turn forks\n",
                "  deferred\n",
            ),
        ),
        (
            DECISION_SRC,
            2,
            concat!(
                "#:\n",
                "Ch\n",
                "Di\n",
                "#:\n",
                "Ch\n",
                "Di\n",
            ),
        ),
        (
            DECISION_SRC,
            1,
            concat!(
                "#\n",
                "C\n",
                "D\n",
                "#\n",
                "C\n",
                "D\n",
            ),
        ),
        (
            LINK_SRC,
            30,
            concat!(
                "┌──────┬─────────────────────┐\n",
                "│ Name │ Notes               │\n",
                "├──────┼─────────────────────┤\n",
                "│ api  │ see alpha beta      │\n",
                "│      │ gamma delta and the │\n",
                "│      │ project             │\n",
                "│      │ documentation or    │\n",
                "│      │ spaced reference    │\n",
                "│      │ now                 │\n",
                "└──────┴─────────────────────┘\n",
            ),
        ),
        (
            ALIGN_SRC,
            80,
            concat!(
                "┌─────────────┬───────┬─────┐\n",
                "│ Name        │ Count │ Mid │\n",
                "├─────────────┼───────┼─────┤\n",
                "│ api         │     7 │  x  │\n",
                "├─────────────┼───────┼─────┤\n",
                "│ web service │ 12345 │ yy  │\n",
                "└─────────────┴───────┴─────┘\n",
            ),
        ),
        (
            ALIGN_SRC,
            20,
            concat!(
                "Name      Count  Mid\n",
                "────────  ─────  ───\n",
                "api           7   x\n",
                "\n",
                "web       12345  yy\n",
                "service          \n",
            ),
        ),
        (
            ALIGN_SRC,
            14,
            concat!(
                "Name: api\n",
                "Count: 7\n",
                "Mid: x\n",
                "──────────────\n",
                "Name\n",
                "  web service\n",
                "Count: 12345\n",
                "Mid: yy\n",
            ),
        ),
        (
            BOLD_SRC,
            80,
            concat!(
                "┌──────────────────────┐\n",
                "│ prefix strong suffix │\n",
                "├──────────────────────┤\n",
                "│ value                │\n",
                "└──────────────────────┘\n",
            ),
        ),
        (
            CJK_TABLE_SRC,
            80,
            concat!(
                "┌──────┬────────────────────────┐\n",
                "│ 名前 │ 説明                   │\n",
                "├──────┼────────────────────────┤\n",
                "│ 漢字 │ 長い説明のテキストです │\n",
                "└──────┴────────────────────────┘\n",
            ),
        ),
        (
            CJK_TABLE_SRC,
            14,
            concat!(
                "名前: 漢字\n",
                "説明\n",
                "  長い説明のテ\n",
                "  キストです\n",
            ),
        ),
        (
            CJK_TABLE_SRC,
            10,
            concat!(
                "名前: 漢字\n",
                "説明\n",
                "  長い説明\n",
                "  のテキス\n",
                "  トです\n",
            ),
        ),
        (
            PATH_SRC,
            58,
            concat!(
                "┌───────────────────────────┬────────────────────────────┐\n",
                "│ File                      │ What changes there         │\n",
                "├───────────────────────────┼────────────────────────────┤\n",
                "│ crates/session/src/store/ │ The fork keeps the history │\n",
                "│ fork_point.rs             │ up to the prompt that was  │\n",
                "│                           │ picked, and nothing after  │\n",
                "│                           │ it                         │\n",
                "├───────────────────────────┼────────────────────────────┤\n",
                "│ docs/guides/moving-a-     │ One paragraph about        │\n",
                "│ session.md                │ folders                    │\n",
                "└───────────────────────────┴────────────────────────────┘\n",
            ),
        ),
        (
            PATH_SRC,
            24,
            concat!(
                "File           What\n",
                "               changes\n",
                "               there\n",
                "─────────────  ─────────\n",
                "crates/        The fork\n",
                "session/src/   keeps the\n",
                "store/fork_    history\n",
                "point.rs       up to the\n",
                "               prompt\n",
                "               that was\n",
                "               picked,\n",
                "               and\n",
                "               nothing\n",
                "               after it\n",
                "\n",
                "docs/guides/   One\n",
                "moving-a-      paragraph\n",
                "session.md     about\n",
                "               folders\n",
            ),
        ),
        (
            KOREAN_SRC,
            58,
            concat!(
                "┌──────┬─────────────┬────────────────┬────────┬─────────┐\n",
                "│ 번호 │ 항목        │ 설명           │ 담당   │ 상태    │\n",
                "├──────┼─────────────┼────────────────┼────────┼─────────┤\n",
                "│    1 │ 로그인 흐름 │ 토큰이         │ 지원팀 │  완료   │\n",
                "│      │             │ 만료되면 다시  │        │         │\n",
                "│      │             │ 로그인을 묻고, │        │         │\n",
                "│      │             │ 입력하던 글은  │        │         │\n",
                "│      │             │ 그대로 둔다.   │        │         │\n",
                "├──────┼─────────────┼────────────────┼────────┼─────────┤\n",
                "│   12 │ 표 그리기   │ 좁은           │ 화면팀 │ 진행 중 │\n",
                "│      │             │ 화면에서는     │        │         │\n",
                "│      │             │ src/tui/       │        │         │\n",
                "│      │             │ blocks.rs가    │        │         │\n",
                "│      │             │ 카드로 바꾼다  │        │         │\n",
                "└──────┴─────────────┴────────────────┴────────┴─────────┘\n",
            ),
        ),
        (
            KOREAN_SRC,
            44,
            concat!(
                "번호  항목    설명           담당    상태\n",
                "────  ──────  ─────────────  ──────  ───────\n",
                "   1  로그인  토큰이         지원팀   완료\n",
                "      흐름    만료되면 다시          \n",
                "              로그인을               \n",
                "              묻고,                  \n",
                "              입력하던 글은          \n",
                "              그대로 둔다.           \n",
                "\n",
                "  12  표      좁은           화면팀  진행 중\n",
                "      그리기  화면에서는             \n",
                "              src/tui/               \n",
                "              blocks.rs가            \n",
                "              카드로 바꾼다          \n",
            ),
        ),
        (
            KOREAN_SRC,
            32,
            concat!(
                "번호: 1\n",
                "항목: 로그인 흐름\n",
                "설명\n",
                "  토큰이 만료되면 다시 로그인을\n",
                "  묻고, 입력하던 글은 그대로\n",
                "  둔다.\n",
                "담당: 지원팀\n",
                "상태: 완료\n",
                "────────────────────────────────\n",
                "번호: 12\n",
                "항목: 표 그리기\n",
                "설명\n",
                "  좁은 화면에서는\n",
                "  src/tui/blocks.rs가 카드로\n",
                "  바꾼다\n",
                "담당: 화면팀\n",
                "상태: 진행 중\n",
            ),
        ),
        (
            KOREAN_SRC,
            18,
            concat!(
                "번호: 1\n",
                "항목: 로그인 흐름\n",
                "설명\n",
                "  토큰이 만료되면\n",
                "  다시 로그인을\n",
                "  묻고, 입력하던\n",
                "  글은 그대로\n",
                "  둔다.\n",
                "담당: 지원팀\n",
                "상태: 완료\n",
                "──────────────────\n",
                "번호: 12\n",
                "항목: 표 그리기\n",
                "설명\n",
                "  좁은 화면에서는\n",
                "  src/tui/\n",
                "  blocks.rs가\n",
                "  카드로 바꾼다\n",
                "담당: 화면팀\n",
                "상태: 진행 중\n",
            ),
        ),
        (
            NARROW_SRC,
            38,
            concat!(
                "Day  Low  High  Wind  Rain  Sun  Moon\n",
                "───  ───  ────  ────  ────  ───  ────\n",
                "Mon   11    19     4     0  yes  new\n",
                "Tue    9    17    12     3  no   new\n",
            ),
        ),
        (
            BREAK_SRC,
            40,
            concat!(
                "┌────────────┬───────────────────────┐\n",
                "│ Step       │ Result                │\n",
                "│ name       │                       │\n",
                "├────────────┼───────────────────────┤\n",
                "│ one        │ bold                  │\n",
                "│ two        │ still bold and a<br>b │\n",
                "│  three     │                       │\n",
                "├────────────┼───────────────────────┤\n",
                "│ <br> stays │                       │\n",
                "│            │ after an empty line   │\n",
                "│            │                       │\n",
                "│            │ end                   │\n",
                "└────────────┴───────────────────────┘\n",
            ),
        ),
        (
            BREAK_SRC,
            14,
            concat!(
                "Step   Result\n",
                "name   \n",
                "─────  ───────\n",
                "one    bold\n",
                "two    still\n",
                " thre  bold\n",
                "e      and\n",
                "       a<br>b\n",
                "\n",
                "<br>   \n",
                "stays  after\n",
                "       an\n",
                "       empty\n",
                "       line\n",
                "       \n",
                "       end\n",
            ),
        ),
        (
            BREAK_SRC,
            10,
            concat!(
                "Step\n",
                "name\n",
                "  one\n",
                "  two \n",
                "   three\n",
                "Result\n",
                "  bold\n",
                "  still\n",
                "  bold and\n",
                "  a<br>b\n",
                "──────────\n",
                "Step\n",
                "name\n",
                "  <br>\n",
                "  stays\n",
                "Result\n",
                "  \n",
                "  after an\n",
                "  empty\n",
                "  line\n",
                "  \n",
                "  end\n",
            ),
        ),
        (
            TOKEN_SRC,
            36,
            concat!(
                "Key                Meaning\n",
                "─────────────────  ─────────────────\n",
                "release-           /usr/local/share/\n",
                "candidate_build-   applications\n",
                "number,            (default).\n",
                "\n",
                "-v                 internationalizat\n",
                "                   ion-of-\n",
                "                   everything!?\n",
                "\n",
                "supercalifragilis  0123456789abcdef0\n",
                "ticexpialidociou   123456789abcdef\n",
                "s...               \n",
            ),
        ),
        (
            TWO_LINKS_SRC,
            24,
            concat!(
                "┌───────────┬──────────┐\n",
                "│ Guide to  │ Where    │\n",
                "│ the       │          │\n",
                "│ settings  │          │\n",
                "├───────────┼──────────┤\n",
                "│ first     │ 가나다   │\n",
                "│ link      │ 라마바사 │\n",
                "│ second    │ 끝       │\n",
                "│ link      │          │\n",
                "└───────────┴──────────┘\n",
            ),
        ),
        (
            TWO_HEADERS_SRC,
            10,
            concat!(
                "First\n",
                "header\n",
                "Second\n",
                "header\n",
            ),
        ),
        (
            TAB_SRC,
            40,
            concat!(
                "┌────────────────┬───────┐\n",
                "│ a b            │ c     │\n",
                "├────────────────┼───────┤\n",
                "│ one  two words │ three │\n",
                "└────────────────┴───────┘\n",
            ),
        ),
    ];
}
