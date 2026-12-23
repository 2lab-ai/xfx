//! What `/copy` can take out of a reply: each block of it under a name.
//!
//! fx v0.0.21's list (`src/core/app/copy_targets.zig@1790ba8e6`), with its
//! names, its order and its bytes. A reply is read with the presenter's own
//! line recognizers ([`super::block_parse`]), so a table is one here when it is
//! one on the screen, and what is copied is the model's source: the pipes of a
//! table, a heading with its `#`, a line ending as it came.
//!
//! - `all` is the newest reply, always first.
//! - `cmd` is a shell block, or an unlabelled one whose first line has a `$ `
//!   prompt. A transcript gives its commands without prompts or output
//!   ([`commands`]).
//! - `code`, `table`, `list` and `heading` are offered wherever they stand;
//!   `paragraph`, `quote`, `footnote`, `definition` and `thematic_break` only
//!   outside another block, which holds them already.
//!
//! **Bounded**: [`MAX_TARGETS`] targets, blocks inside blocks to
//! [`MAX_NESTING`], names of [`MAX_NAME`] bytes. A name is ASCII letters,
//! digits and `_`, so nothing a model writes in one can move the cursor.

use std::collections::{HashMap, HashSet};

use super::ansi::MAX_PIPE_BUFFER_BYTES;
use super::block_parse::{self as bp, CodeFence};
use super::text_util as tu;

mod commands;

/// One thing `/copy` can put on the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) name: String,
    pub(crate) text: String,
}

/// The most targets offered, the newest reply's first.
const MAX_TARGETS: usize = 1000;
/// How deep a block inside a quote, a list or a footnote is read.
const MAX_NESTING: usize = 16;
/// The longest name, in bytes.
const MAX_NAME: usize = 48;
/// The words of a block that go into its name.
const MAX_WORDS: usize = 4;
/// What two names may share and still be cut to one beginning when a number
/// goes after them: a longest number's twenty digits, its `_`, and one byte
/// more for a `_` the cut leaves at the end.
const NUMBERED_TOGETHER: usize = MAX_NAME - 22;

/// The targets of `replies`, which come newest first.
pub(crate) fn collect<R: AsRef<str>>(replies: &[R]) -> Vec<Target> {
    let mut found = Found::default();
    let newest = replies.first().map_or("", AsRef::as_ref);
    found.add("all", b"", newest.as_bytes().to_vec());
    for reply in replies {
        found.scan(reply.as_ref().as_bytes(), 0);
    }
    found.targets
}

/// The targets so far and the names they took.
#[derive(Default)]
struct Found {
    targets: Vec<Target>,
    used: HashSet<String>,
    /// The next number for a taken name, by the beginning it shares with the
    /// names cut like it, so a reply full of one name never counts from 2 again.
    numbers: HashMap<String, usize>,
}

impl Found {
    fn full(&self) -> bool {
        self.targets.len() >= MAX_TARGETS
    }

    /// Offers `text` as `kind`, named after the first words of `label`.
    fn add(&mut self, kind: &str, label: &[u8], text: Vec<u8>) {
        if self.full() {
            return;
        }
        let name = self.unused(name_of(kind, label));
        self.used.insert(name.clone());
        self.targets.push(Target {
            name,
            text: tu::into_string(text),
        });
    }

    fn unused(&mut self, name: String) -> String {
        if !self.used.contains(&name) {
            return name;
        }
        let group = &name[..name.len().min(NUMBERED_TOGETHER)];
        let next = self.numbers.entry(group.to_string()).or_insert(2);
        loop {
            let number = format!("_{next}");
            *next += 1;
            let kept = &name[..name.len().min(MAX_NAME - number.len())];
            let numbered = format!("{}{number}", kept.trim_end_matches('_'));
            if !self.used.contains(&numbered) {
                return numbered;
            }
        }
    }

    /// Offers every block of `source`, which is `depth` blocks deep.
    fn scan(&mut self, source: &[u8], depth: usize) {
        let mut lines = Lines { source, at: 0 };
        let mut after_blank = true;
        while !self.full() {
            let Some(line) = lines.next() else { return };
            let opens = after_blank;
            after_blank = tu::is_blank_markdown_line(line.text);
            if !after_blank {
                self.block(line, &mut lines, opens, depth);
            }
        }
    }

    /// Offers the block that starts with `line`, and moves `lines` past it.
    /// `opens` says that a blank line, or the start, came before it.
    fn block(&mut self, line: Line<'_>, lines: &mut Lines<'_>, opens: bool, depth: usize) {
        let outermost = depth == 0;
        let item = list_content(line.text);
        // As the screen reads an indent after a blank line.
        if opens
            && bp::has_indented_code_prefix(line.text)
            && (item.is_none() || tu::left_trim(line.text).starts_with(b"+ "))
        {
            return self.indented_code(line, lines);
        }
        if let Some(note) = bp::parse_footnote_definition(line.text) {
            lines.skip_while(|next| bp::footnote_continuation_body(next.text).is_some());
            let source = lines.since(line);
            if outermost {
                self.add("footnote", note.label, source.to_vec());
            }
            return self.scan_inside(depth, || {
                let mut first = true;
                each_line(source, |text| {
                    if std::mem::take(&mut first) {
                        note.body
                    } else {
                        bp::footnote_continuation_body(text).unwrap_or(text)
                    }
                })
            });
        }
        if let Some(fence) = bp::parse_code_fence(line.text) {
            let body = lines.fenced(fence);
            let code = each_line(body, |text| bp::strip_fence_indent(text, fence.indent));
            return self.code(bp::code_fence_language(line.text), code);
        }
        if let Some(quote) = bp::parse_blockquote(line.text) {
            return self.quote(line, quote.content, lines, depth);
        }
        if bp::is_pipe_line(line.text) && !item_holds_table(line.text, *lines) {
            let is_table = pipe_block(line, lines);
            if is_table || outermost {
                let kind = if is_table { "table" } else { "paragraph" };
                self.add(kind, line.text, lines.since(line).to_vec());
            }
            return;
        }
        if bp::is_horizontal_rule(line.text) {
            if outermost {
                self.add("thematic_break", b"", lines.since(line).to_vec());
            }
            return;
        }
        if let Some(content) = item {
            list_block(line, content, lines);
            let source = lines.since(line);
            self.add("list", content, source.to_vec());
            return self.scan_inside(depth, || unwrap_list(source, indentation(line.text)));
        }
        if let Some(header) = bp::parse_header(line.text) {
            return self.add("heading", header.content, lines.since(line).to_vec());
        }
        if let Some(next) = lines.peek().filter(|_| bp::is_setext_candidate(line.text)) {
            if bp::parse_setext_underline(next.text).is_some() {
                lines.next();
                return self.add("heading", line.text, lines.since(line).to_vec());
            }
            if bp::definition_marker_body(next.text).is_some() {
                lines.next();
                lines.skip_while(|next| {
                    !bp::is_pipe_line(next.text) && bp::definition_marker_body(next.text).is_some()
                });
                if outermost {
                    self.add("definition", line.text, lines.since(line).to_vec());
                }
                return;
            }
        }
        while let Some(next) = lines.peek() {
            let mut after = *lines;
            after.next();
            if tu::is_blank_markdown_line(next.text) || starts_block(next.text, after) {
                break;
            }
            *lines = after;
        }
        if outermost {
            self.add("paragraph", line.text, lines.since(line).to_vec());
        }
    }

    /// Offers what `inner` unwraps, one block deeper.
    fn scan_inside(&mut self, depth: usize, inner: impl FnOnce() -> Vec<u8>) {
        if depth < MAX_NESTING {
            self.scan(&inner(), depth + 1);
        }
    }

    /// Blank lines belong to the code only when more of it follows them.
    fn indented_code(&mut self, line: Line<'_>, lines: &mut Lines<'_>) {
        let mut label = content(line.text);
        let mut ahead = *lines;
        while let Some(next) = ahead.next() {
            if tu::is_blank_markdown_line(next.text) {
                continue;
            }
            if !bp::has_indented_code_prefix(next.text) {
                break;
            }
            if label.is_empty() {
                label = content(next.text);
            }
            *lines = ahead;
        }
        let code = each_line(lines.since(line), |text| {
            if bp::has_indented_code_prefix(text) && !tu::is_blank_markdown_line(text) {
                bp::deindent_code_line(text)
            } else {
                text
            }
        });
        self.add("code", label, code);
    }

    fn quote(&mut self, line: Line<'_>, first: &[u8], lines: &mut Lines<'_>, depth: usize) {
        let mut label = content(first).to_vec();
        let mut inside = Quoted::default();
        inside.read(first);
        lines.skip_while(|next| {
            let text = match bp::parse_blockquote(next.text) {
                Some(quote) => {
                    inside.read(quote.content);
                    quote.content
                }
                None if inside.lazy && bp::is_lazy_blockquote_continuation(next.text) => next.text,
                None => return false,
            };
            if label.is_empty() {
                label = content(text).to_vec();
            }
            true
        });
        let source = lines.since(line);
        if depth == 0 {
            self.add("quote", &label, source.to_vec());
        }
        self.scan_inside(depth, || {
            each_line(source, |text| {
                if bp::parse_blockquote(text).is_none() {
                    return text;
                }
                let past = &text[indentation(text) + 1..];
                past.strip_prefix(b" ").unwrap_or(past)
            })
        });
    }

    /// Offers a block's `code`: as a command when it is a shell's, or a
    /// transcript of one.
    fn code(&mut self, language: &[u8], code: Vec<u8>) {
        let shell = is_shell(language);
        let first = first_code_line(&code, shell).to_vec();
        let label = |line: &[u8]| if line.is_empty() { language } else { line }.to_vec();
        // Only the first command's prompt makes a transcript: a later `$ `,
        // one in a here-document, is text.
        let prompted = commands::prompted(&first).is_some();
        if prompted && (shell || language.is_empty()) {
            let commands = commands::of(&code);
            let label = label(first_code_line(&commands, true));
            self.add("cmd", &label, commands);
        } else {
            let kind = if shell { "cmd" } else { "code" };
            self.add(kind, &label(&first), code);
        }
    }
}

/// `kind` and the first words of `label`, in lower case with `_` between them.
fn name_of(kind: &str, label: &[u8]) -> String {
    let mut name = kind.to_string();
    let words = label
        .split(|byte| !byte.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty());
    for word in words.take(MAX_WORDS) {
        // A `_` alone at the end would name nothing.
        if name.len() + 2 > MAX_NAME {
            break;
        }
        name.push('_');
        for byte in word.iter().take(MAX_NAME - name.len()) {
            name.push(char::from(byte.to_ascii_lowercase()));
        }
    }
    name
}

/// One line of a reply: its text, and where it and its ending are.
#[derive(Clone, Copy)]
struct Line<'a> {
    /// Without its LF or CRLF.
    text: &'a [u8],
    start: usize,
    end: usize,
}

/// The lines of `source` from `at` on. A copy looks ahead.
#[derive(Clone, Copy)]
struct Lines<'a> {
    source: &'a [u8],
    at: usize,
}

impl<'a> Iterator for Lines<'a> {
    type Item = Line<'a>;

    fn next(&mut self) -> Option<Line<'a>> {
        let start = self.at;
        if start == self.source.len() {
            return None;
        }
        let ending = tu::index_of_scalar_pos(self.source, start, b'\n');
        self.at = ending.map_or(self.source.len(), |at| at + 1);
        let whole = &self.source[start..ending.unwrap_or(self.source.len())];
        let text = match ending {
            Some(_) => whole.strip_suffix(b"\r").unwrap_or(whole),
            None => whole,
        };
        Some(Line {
            text,
            start,
            end: self.at,
        })
    }
}

impl<'a> Lines<'a> {
    fn peek(&self) -> Option<Line<'a>> {
        let mut ahead = *self;
        ahead.next()
    }

    fn skip_while(&mut self, mut keep: impl FnMut(Line<'a>) -> bool) {
        while let Some(line) = self.peek() {
            if !keep(line) {
                break;
            }
            self.at = line.end;
        }
    }

    /// Everything from `line` up to here, as it was written.
    fn since(&self, line: Line<'_>) -> &'a [u8] {
        &self.source[line.start..self.at]
    }

    /// The body of the fence just opened, and past its closing line. One
    /// nobody closes runs to the end.
    fn fenced(&mut self, fence: CodeFence) -> &'a [u8] {
        let start = self.at;
        for line in self.by_ref() {
            if bp::closes_code_fence(line.text, fence) {
                return &self.source[start..line.start];
            }
        }
        &self.source[start..]
    }
}

/// `source` with each line's text put through `change`, its ending kept.
fn each_line<'a>(source: &'a [u8], mut change: impl FnMut(&'a [u8]) -> &'a [u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(source.len());
    for line in (Lines { source, at: 0 }) {
        out.extend_from_slice(change(line.text));
        out.extend_from_slice(&source[line.start + line.text.len()..line.end]);
    }
    out
}

/// A line without the bytes round its content.
fn content(line: &[u8]) -> &[u8] {
    let blank = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r');
    let start = line.iter().position(|byte| !blank(byte));
    let end = line.iter().rposition(|byte| !blank(byte));
    match (start, end) {
        (Some(start), Some(end)) => &line[start..=end],
        _ => &[],
    }
}

fn is_shell(language: &[u8]) -> bool {
    ["sh", "shell", "bash", "zsh", "fish"]
        .iter()
        .any(|name| language.eq_ignore_ascii_case(name.as_bytes()))
}

/// The first line with code on it: in a shell block, not a comment.
fn first_code_line(code: &[u8], shell: bool) -> &[u8] {
    Lines {
        source: code,
        at: 0,
    }
    .map(|line| line.text)
    .find(|line| {
        let line = content(line);
        !(line.is_empty() || shell && line[0] == b'#')
    })
    .unwrap_or(&[])
}

fn indentation(line: &[u8]) -> usize {
    line.len() - tu::left_trim(line).len()
}

/// What follows a list item's marker.
fn item_content(line: &[u8]) -> Option<&[u8]> {
    bp::parse_unordered_list(line)
        .map(|item| item.content)
        .or_else(|| bp::parse_ordered_list(line).map(|item| item.content))
}

/// The same past the item's task box, if it has one.
fn list_content(line: &[u8]) -> Option<&[u8]> {
    let content = item_content(line)?;
    Some(bp::parse_task_list_item(content).map_or(content, |task| task.content))
}

/// The column a list item's content starts in: its own lines are indented to
/// it.
fn item_column(line: &[u8]) -> Option<usize> {
    item_content(line).map(|content| line.len() - content.len())
}

/// Whether the pipes of `line` belong to a block its list item holds, rather
/// than to a table whose first row happens to begin like an item. `after` is
/// what follows `line`.
fn item_holds_table(line: &[u8], after: Lines<'_>) -> bool {
    let (Some(content), Some(column)) = (list_content(line), item_column(line)) else {
        return false;
    };
    tu::left_trim(content).starts_with(b"|")
        || bp::parse_blockquote(content).is_some()
        || bp::parse_code_fence(content).is_some()
        || list_content(content).is_some()
        || after.peek().is_some_and(|next| {
            indentation(next.text) >= column
                && bp::is_pipe_line(next.text)
                && bp::is_separator_line(next.text)
        })
}

/// Whether `line` ends the paragraph or the item before it. `after` is what
/// follows `line`.
fn starts_block(line: &[u8], after: Lines<'_>) -> bool {
    if bp::parse_footnote_definition(line).is_some()
        || bp::parse_code_fence(line).is_some()
        || bp::parse_blockquote(line).is_some()
        || bp::parse_header(line).is_some()
        || bp::is_horizontal_rule(line)
        || list_content(line).is_some()
    {
        return true;
    }
    after.peek().is_some_and(|next| {
        bp::is_pipe_line(line)
            || bp::is_setext_candidate(line)
                && (bp::parse_setext_underline(next.text).is_some()
                    || bp::definition_marker_body(next.text).is_some())
    })
}

/// Moves past the lines with pipes that stand together with `first`, as many
/// as the presenter holds, and says whether they are a table.
fn pipe_block(first: Line<'_>, lines: &mut Lines<'_>) -> bool {
    let is_table = lines
        .peek()
        .is_some_and(|next| bp::is_separator_line(next.text));
    let start = lines.at;
    let mut held = first.text.len() + 1;
    lines.skip_while(|next| {
        let more = next.text.len() + 1;
        let fits = bp::is_pipe_line(next.text) && held + more <= MAX_PIPE_BUFFER_BYTES;
        held += more;
        fits
    });
    is_table && lines.at > start
}

/// What the lines of a quote so far leave open: only a paragraph goes on in a
/// line without the `>`.
#[derive(Default)]
struct Quoted {
    fence: Option<CodeFence>,
    pipes: bool,
    lazy: bool,
}

impl Quoted {
    fn read(&mut self, line: &[u8]) {
        self.lazy = false;
        if let Some(fence) = self.fence {
            if bp::closes_code_fence(line, fence) {
                self.fence = None;
            }
            return;
        }
        let pipes = bp::is_pipe_line(line);
        if self.pipes && pipes {
            return;
        }
        let mut inner = line;
        while let Some(content) = list_content(inner) {
            inner = content;
        }
        self.fence = bp::parse_code_fence(inner);
        self.pipes = pipes && self.fence.is_none();
        self.lazy = self.fence.is_none() && !pipes && bp::is_blockquote_paragraph(line);
    }
}

/// Moves past the list that starts with `line`, whose first item holds
/// `first`: its items, the lines indented under one, a paragraph that goes on
/// without the indent, and the blank lines between.
fn list_block(line: Line<'_>, first: &[u8], lines: &mut Lines<'_>) {
    struct Level {
        indent: usize,
        column: usize,
    }
    let base = indentation(line.text);
    // The items open now, the innermost last. There is always one.
    let mut levels = vec![Level {
        indent: base,
        column: item_column(line.text).unwrap_or(base),
    }];
    let mut fence = bp::parse_code_fence(first);
    loop {
        let mut ahead = *lines;
        let mut gap = false;
        let next = loop {
            match ahead.next() {
                Some(next) if tu::is_blank_markdown_line(next.text) => gap = true,
                Some(next) => break next,
                // Blank lines to the end are a fence's, and nobody else's.
                None => {
                    if fence.is_some() {
                        *lines = ahead;
                    }
                    return;
                }
            }
        };
        let indent = indentation(next.text);
        let column = levels.last().map_or(base, |level| level.column);
        if let Some(open) = fence {
            if indent < column {
                lines.at = next.start;
                return;
            }
            if bp::closes_code_fence(next.text, open) {
                fence = None;
            }
        } else if let (Some(column), Some(content)) =
            (item_column(next.text), list_content(next.text))
        {
            if indent < base {
                return;
            }
            levels.retain(|level| level.indent < indent);
            levels.push(Level { indent, column });
            fence = bp::parse_code_fence(content);
        } else {
            while let [.., outer, inner] = &levels[..] {
                if indent >= inner.column || indent < outer.column {
                    break;
                }
                levels.pop();
            }
            if levels.last().is_some_and(|level| indent >= level.column) {
                fence = bp::parse_code_fence(next.text);
            } else if gap || starts_block(next.text, ahead) {
                return;
            }
        }
        *lines = ahead;
    }
}

/// `source`, a list whose items are indented by `base`, without their markers
/// and the indent under them.
fn unwrap_list(source: &[u8], base: usize) -> Vec<u8> {
    let mut column = 0;
    // The fence that an item's own line opened, and the indent its body loses.
    let mut fence: Option<(CodeFence, usize)> = None;
    let mut at = 0;
    each_line(source, |line| {
        let start = at;
        at = tu::index_of_scalar_pos(source, start, b'\n').map_or(source.len(), |end| end + 1);
        if let Some((open, indent)) = fence {
            if bp::closes_code_fence(line, open) {
                fence = None;
            }
            return bp::strip_fence_indent(line, indent);
        }
        let item = item_column(line).filter(|_| indentation(line) == base);
        let (Some(own), Some(mut body)) = (item, list_content(line)) else {
            return bp::strip_fence_indent(line, column);
        };
        column = own;
        if let Some(open) = bp::parse_code_fence(body) {
            let mut opens_at = line.len() - body.len();
            // Past a task box the blanks before the fence are of its column,
            // and leave its line, so that they come off the body once.
            if opens_at > column {
                opens_at += open.indent;
                body = &body[open.indent..];
            }
            let rest = Lines { source, at };
            fence = Some((open, body_indent(rest, open, column, opens_at)));
        }
        body
    })
}

/// The indent of a fence's body in `rest`. A fence past a task box stands right
/// of its item's `column`, and its body stands under either: the least of its
/// lines says which, between the two.
fn body_indent(rest: Lines<'_>, open: CodeFence, column: usize, opens_at: usize) -> usize {
    rest.map(|line| line.text)
        .take_while(|line| !bp::closes_code_fence(line, open))
        .filter(|line| !tu::is_blank_markdown_line(line))
        .map(indentation)
        .min()
        .unwrap_or(opens_at)
        .clamp(column, opens_at)
}

#[cfg(test)]
mod tests;
