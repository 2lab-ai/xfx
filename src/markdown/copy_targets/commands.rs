//! The commands of a shell transcript: what a person pastes into a shell from
//! one, without its prompts and without its output.
//!
//! fx v0.0.21's reader (`promptedCommands` and `ShellCommand`,
//! `src/core/app/copy_targets.zig:408-707@1790ba8e6`, with `opensArrayAt` of
//! `src/core/shell_command/command_lex.zig:491`). A command goes on past its
//! line through a `\` before the line ending, or through a quote or a
//! substitution still open, so the reader follows a POSIX shell's quoting
//! (Shell Command Language 2.2, 2.3 and 2.6), bash's process substitution, and
//! the patterns of ksh and zsh, whose `#` starts no comment.
//!
//! It reads no grammar: a `case` pattern without its optional `(` closes a
//! `$(` early. Whether a command may run is `crate::permission`'s, never this.

use super::Lines;

/// Deeper than anyone writes. A deeper command ends at its line.
const MAX_DEPTH: usize = 16;

/// What follows a `$ ` prompt on `line`, if it has one.
pub(super) fn prompted(line: &[u8]) -> Option<&[u8]> {
    let start = line
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\r'))?;
    line[start..].strip_prefix(b"$ ")
}

/// The commands of `transcript`: each prompted line without its prompt, and as
/// written the lines its command goes on to.
pub(super) fn of(transcript: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut open: Option<Command> = None;
    for line in (Lines {
        source: transcript,
        at: 0,
    }) {
        let (mut command, text) = match open.take() {
            Some(command) => (command, line.text),
            None => match prompted(line.text) {
                Some(text) => (Command::default(), text),
                None => continue,
            },
        };
        out.extend_from_slice(text);
        out.extend_from_slice(&transcript[line.start + line.text.len()..line.end]);
        if command.goes_on_after(text) {
            open = Some(command);
        }
    }
    out
}

/// What the bytes being read stand in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inside {
    Single,
    Double,
    /// `$'...'`, where a `\` quotes the next byte.
    AnsiC,
    Backquotes,
    /// `$(...)`, `<(...)` or `>(...)`, whose `)` its word goes on after.
    Substitution,
    /// A `(` where a command starts, whose `)` ends a word.
    Subshell,
    /// `@(a|b)` or `test(N)`: part of its word, line endings included.
    Pattern,
    /// `${...}`.
    Parameter,
}

/// What one byte does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Does {
    /// It is part of a word, or of what is quoted.
    Goes,
    /// It ends a word, so a `#` after it starts a comment.
    Ends,
    Opens(Inside),
    Closes,
    Comments,
}

/// One command, read line by line.
#[derive(Default)]
struct Command {
    /// What is open, the innermost last.
    open: Vec<Inside>,
    in_word: bool,
    /// A `$` ended the line before a continued one, so its next byte is on this
    /// line; and whether `$'` quotes there.
    dollar: Option<bool>,
    /// The same for a `<` or a `>`, whose `(` opens a substitution.
    angle: bool,
    /// What was read, as the shell joins it: without the continued line
    /// endings. The rules that look back from a `(` read it.
    joined: Vec<u8>,
    /// Only blanks came since the `(` of a [`Inside::Pattern`]: closed now, it
    /// is a function's `()`, after which a word ends.
    empty: bool,
}

impl Command {
    /// Reads `line`, and says whether the command goes on to the next one.
    fn goes_on_after(&mut self, line: &[u8]) -> bool {
        let mut angle = std::mem::take(&mut self.angle);
        let mut at = 0;
        while at < line.len() {
            let byte = line[at];
            let after_angle = std::mem::take(&mut angle);
            let inside = self.open.last().copied();
            if byte == b'\\' && inside != Some(Inside::Single) {
                let Some(quoted) = line.get(at + 1) else {
                    self.angle = after_angle;
                    return true;
                };
                self.dollar = None;
                self.joined.extend([b'\\', *quoted]);
                self.in_word = true;
                self.empty = false;
                at += 2;
                continue;
            }
            let next = line.get(at + 1).copied().unwrap_or(b'\n');
            let continued = self
                .dollar
                .take()
                .map(|quotes| after_dollar(byte, quotes))
                .filter(|does| *does != Does::Goes);
            if byte == b'$' && line[at + 1..] == *b"\\" {
                self.dollar = self.dollar_opens(inside);
            }
            let does = continued.unwrap_or_else(|| self.read(byte, next, inside, after_angle));
            if !matches!(byte, b' ' | b'\t') && does != Does::Closes {
                self.empty = false;
            }
            let start = at;
            at += 1;
            match does {
                Does::Goes => self.in_word = true,
                Does::Ends => {
                    self.in_word = false;
                    angle = matches!(byte, b'<' | b'>');
                }
                Does::Opens(what) => {
                    if self.open.len() == MAX_DEPTH {
                        return false;
                    }
                    // An operator before the `(` makes it a pattern even when
                    // it holds nothing, and so does a pattern around it.
                    self.empty = what == Inside::Pattern
                        && inside != Some(Inside::Pattern)
                        && !ends_in_operator(&self.joined);
                    self.open.push(what);
                    if byte == b'$' {
                        at += 1;
                    }
                    self.in_word = !matches!(what, Inside::Substitution | Inside::Subshell);
                }
                Does::Closes => {
                    let closed = self.open.pop();
                    let ends = closed == Some(Inside::Subshell)
                        || closed == Some(Inside::Pattern) && self.empty;
                    self.in_word = !ends;
                    self.empty = false;
                }
                Does::Comments => {
                    self.joined.push(b'\n');
                    return !self.open.is_empty();
                }
            }
            self.joined.extend_from_slice(&line[start..at]);
        }
        // The line ending: it is no `(` for a `$` carried this far, it is what
        // a pattern holds, and it ends a word but inside quotes.
        self.dollar = None;
        self.empty = false;
        self.joined.push(b'\n');
        if matches!(
            self.open.last(),
            Some(Inside::Substitution | Inside::Subshell)
        ) {
            self.in_word = false;
        }
        !self.open.is_empty()
    }

    /// What `byte` does before `next`, by what it stands in.
    fn read(&self, byte: u8, next: u8, inside: Option<Inside>, after_angle: bool) -> Does {
        use Does::{Closes, Ends, Goes, Opens};
        use Inside::{
            AnsiC, Backquotes, Double, Parameter, Pattern, Single, Subshell, Substitution,
        };
        match (inside, byte) {
            (Some(Single | AnsiC), b'\'') => Closes,
            (Some(Single | AnsiC), _) => Goes,
            (Some(Backquotes), b'`') => Closes,
            (Some(Backquotes), _) => Goes,
            (Some(Double), b'"') | (Some(Parameter), b'}') => Closes,
            (Some(Double | Parameter), b'`') => Opens(Backquotes),
            (Some(Double), b'$') => after_dollar(next, false),
            (Some(Double), _) => Goes,
            (Some(Parameter), b'"') => Opens(Double),
            (Some(Parameter), b'\'') if !self.double_quoted() => Opens(Single),
            (Some(Parameter), b'$') => after_dollar(next, !self.double_quoted()),
            (Some(Parameter), _) => Goes,
            (Some(_), b')') => Closes,
            (_, b'(') if after_angle => Opens(Substitution),
            (Some(Pattern), b'(') => Opens(Pattern),
            (Some(Pattern), b'#') => Goes,
            (_, b'(') if self.in_word && !assigns_array(&self.joined) => Opens(Pattern),
            (Some(_), b'(') => Opens(Subshell),
            (None, b'(' | b')') => Ends,
            (_, b'\'') => Opens(Single),
            (_, b'"') => Opens(Double),
            (_, b'`') => Opens(Backquotes),
            (_, b'$') => after_dollar(next, true),
            (_, b'#') if !self.in_word => Does::Comments,
            (_, b' ' | b'\t' | b';' | b'&' | b'|' | b'<' | b'>') => Ends,
            _ => Goes,
        }
    }

    /// Whether a `$` read inside `inside` can open anything, and then whether
    /// `$'` quotes.
    fn dollar_opens(&self, inside: Option<Inside>) -> Option<bool> {
        match inside {
            Some(Inside::Single | Inside::AnsiC | Inside::Backquotes) => None,
            Some(Inside::Double) => Some(false),
            Some(Inside::Parameter) => Some(!self.double_quoted()),
            _ => Some(true),
        }
    }

    /// Whether the innermost `${...}` stands in double quotes, where a `'` is
    /// text. A substitution between them quotes for itself.
    fn double_quoted(&self) -> bool {
        self.open
            .iter()
            .rev()
            .skip(1)
            .find_map(|inside| match inside {
                Inside::Double => Some(true),
                Inside::Substitution | Inside::Subshell => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }
}

/// What a `$` opens with the byte after it.
fn after_dollar(next: u8, quotes: bool) -> Does {
    match next {
        b'(' => Does::Opens(Inside::Substitution),
        b'{' => Does::Opens(Inside::Parameter),
        b'\'' if quotes => Does::Opens(Inside::AnsiC),
        _ => Does::Goes,
    }
}

/// Whether the byte after `before` is quoted by a `\`: an odd run of them ends
/// `before`.
fn escapes(before: &[u8]) -> bool {
    before
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        == 1
}

/// The last byte of `text` that no `\` quotes, and what comes before it.
fn unquoted_end(text: &[u8]) -> Option<(u8, &[u8])> {
    let (last, before) = text.split_last()?;
    (!escapes(before)).then_some((*last, before))
}

/// Whether `text` ends in the operator of a ksh pattern.
fn ends_in_operator(text: &[u8]) -> bool {
    matches!(
        unquoted_end(text),
        Some((b'@' | b'?' | b'*' | b'+' | b'!', _))
    )
}

/// Whether a `(` after `text` holds an array's words, as in `files=(a b)` or
/// `files+=(c)`.
fn assigns_array(text: &[u8]) -> bool {
    let Some(name) = text.strip_suffix(b"=") else {
        return false;
    };
    let name = name.strip_suffix(b"+").unwrap_or(name);
    let is_name = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    let start = name
        .iter()
        .rposition(|byte| !is_name(byte))
        .map_or(0, |at| at + 1);
    let (before, name) = name.split_at(start);
    if name.first().is_none_or(u8::is_ascii_digit) {
        return false;
    }
    if before.is_empty() {
        return true;
    }
    matches!(
        unquoted_end(before),
        Some((b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(', _))
    ) && !redirects(before)
}

/// Whether the word after `text` is where a redirection goes, which assigns
/// nothing: zsh reads `> a=(x)` as a file's pattern.
fn redirects(text: &[u8]) -> bool {
    let mut text = text;
    loop {
        let Some((last, before)) = unquoted_end(text) else {
            return false;
        };
        let angle =
            |of: &[u8]| matches!(unquoted_end(before), Some((byte, _)) if of.contains(&byte));
        match last {
            b' ' | b'\t' => text = before,
            b'<' | b'>' => return true,
            b'&' => return angle(b"<>"),
            b'|' => return angle(b">"),
            // `<<-`, and no `<-` or `<<<-`, whose `-` is where they go.
            b'-' => return angles(before) == 2,
            _ => return false,
        }
    }
}

/// How many `<` end `text`.
fn angles(text: &[u8]) -> usize {
    let mut text = text;
    let mut count = 0;
    while let Some((b'<', before)) = unquoted_end(text) {
        count += 1;
        text = before;
    }
    count
}
