//! What a row of the transcript says of a call beyond its one argument: which
//! part of a file a read asked for, the steps of a command, and in a few words
//! why a call failed.
//!
//! Made where the call and its result are still whole -- the row's own argument
//! is spelled for a terminal and bounded, and a result is not sent to the
//! screen -- and by one function for a turn that runs and for one a session
//! log gives back, so a resumed session's rows say what they said.

use super::short_command::Steps;
use super::spec::{Activity, Outcome, Shown};

/// What a call's arguments say besides [`Shown::target`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum About {
    #[default]
    Nothing,
    /// The lines a `read_file` asked for.
    Lines {
        first: Option<u64>,
        count: Option<u64>,
    },
    /// The folder a search looks in, when it names one.
    Folder(String),
    Command {
        steps: Steps,
        /// Tells the command from every other one, where its row's text may
        /// be cut.
        key: u64,
    },
    /// The words for an MCP server's tool (`crate::mcp::words`).
    Mcp(String),
}

impl About {
    pub fn command(command: &str) -> Self {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut key = DefaultHasher::new();
        command.hash(&mut key);
        Self::Command {
            steps: Steps::of(command),
            key: key.finish(),
        }
    }
}

/// What a call's row says once it has ended, besides how.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct End {
    /// Why it failed ([`reason`]).
    pub reason: Option<String>,
    /// The file it read or changed ([`super::Watched::file`]).
    pub file: Option<String>,
}

/// The longest reason a row is given, in bytes.
const REASON_BYTES: usize = 160;

/// Why a call failed, in one line for its row: of a command, the line of its
/// output that says so; of a file change, a few plain words; of any other
/// call, the first sentence of its result. `None` for a call that did not
/// fail, and for one that left nothing to say in a sentence.
pub fn reason(shown: &Shown, ok: bool, outcome: Outcome, output: &str) -> Option<String> {
    let said = match outcome {
        Outcome::Exited(0) => return None,
        Outcome::Exited(_) | Outcome::Signalled(_) | Outcome::TimedOut => {
            let printed = printed(output)?;
            let programs: Vec<&str> = match &shown.about {
                About::Command { steps, .. } => steps.programs().collect(),
                _ => Vec::new(),
            };
            message(verdict(&printed, &programs)?).to_string()
        }
        Outcome::Finished if output.starts_with(super::spec::EXECUTION_FAILURE) => return None,
        Outcome::Finished if !ok => match shown.presentation.activity {
            Activity::Write | Activity::Edit => change_words(output),
            _ => first_sentence(first_line(&failure_text(output))?).to_string(),
        },
        _ => return None,
    };
    let line = one_line(&said, REASON_BYTES);
    (!line.is_empty()).then_some(line)
}

/// What a failed call's result says: its text, or the text an MCP server put
/// in its answer.
fn failure_text(output: &str) -> String {
    let server_said = || {
        let answer: serde_json::Value = serde_json::from_str(output).ok()?;
        let content = answer.get("result")?.get("content")?.as_array()?;
        let texts = content.iter().filter_map(|part| part.get("text")?.as_str());
        Some(texts.collect::<Vec<_>>().join("\n"))
    };
    match output.starts_with("{\"server\":") {
        true => server_said().unwrap_or_default(),
        false => output.to_string(),
    }
}

/// Why a file was not changed, in the few words a row has room for.
fn change_words(output: &str) -> String {
    let words = output
        .strip_prefix("edit_file ")
        .or(output.strip_prefix("write_file "))
        .or(output.strip_prefix("create_folder "))
        .unwrap_or(output);
    if words.starts_with("made no change: old_string was not found") {
        return "text not found".to_string();
    }
    if let Some(rest) = words.strip_prefix("made no change: old_string appears ") {
        let times: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !times.is_empty() {
            return format!("text found {times} times");
        }
    }
    if words.starts_with("refuses `") && words.contains("one change may carry at most") {
        return "file too large".to_string();
    }
    if words.starts_with("will not replace `") {
        for (said, short) in [
            ("because this session has not read it", "not read yet"),
            (
                "because this session has only read part of it",
                "only read in part",
            ),
            (
                "because it changed after this session read it",
                "changed since it was read",
            ),
        ] {
            if words.contains(said) {
                return short.to_string();
            }
        }
    }
    let words = words.strip_prefix("failed: ").unwrap_or(words);
    first_line(words).map_or(String::new(), |line| first_sentence(line).to_string())
}

/// Both streams of a command, out of the frame `terminal` reports them in.
fn printed(output: &str) -> Option<String> {
    let (_, rest) = output.split_once("<stdout>\n")?;
    let (stdout, rest) = rest.rsplit_once("</stdout>\n<stderr>\n")?;
    let (stderr, _) = rest.rsplit_once("</stderr>")?;
    let plain = |stream: &str| {
        stream
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    };
    let mut both = plain(stdout);
    if !both.is_empty() && !both.ends_with('\n') {
        both.push('\n');
    }
    both.push_str(&plain(stderr));
    Some(both)
}

/// The line of a command's output that says what went wrong
/// (`verdictLine`, `vercel-labs/fx@v0.0.21
/// src/ui/transcript/tool_group_projection.zig:7995-8020`): the first that
/// reports an error or a failure, else the last where one of `programs` or its
/// shell speaks, else the first that names one, else the heading of the list
/// the output ends with, else the last line.
fn verdict<'a>(text: &'a str, programs: &[&str]) -> Option<&'a str> {
    let mut named = None;
    let mut spoken = None;
    for line in lines(text) {
        match failure_word(line) {
            Some(Said::Reports) => return Some(line),
            Some(Said::Names) if named.is_none() => named = Some(line),
            _ => {}
        }
        if speaks(line, programs) {
            spoken = Some(line);
        }
    }
    spoken
        .or(named)
        .or_else(|| list_heading(text))
        .or_else(|| lines(text).last())
}

/// `text`'s lines that say something, without the blanks around each.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .map(|line| line.trim_matches([' ', '\t', '\r']))
        .filter(|line| !line.is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Said {
    Names,
    Reports,
}

/// Whether `line` holds `error` or `fail` as a word of its own -- `errors`,
/// `failed`, the end of `TypeError`, but not `error_code` -- and whether that
/// word reports: it starts the line or stands before a colon.
fn failure_word(line: &str) -> Option<Said> {
    let bytes = line.as_bytes();
    let starts = |at: usize, word: &str| {
        bytes
            .get(at..at + word.len())
            .is_some_and(|found| found.eq_ignore_ascii_case(word.as_bytes()))
    };
    let mut found = None;
    for stem in ["error", "fail"] {
        for at in 0..bytes.len() {
            if !starts(at, stem) {
                continue;
            }
            let mut end = at + stem.len();
            if let Some(ending) = ["ures", "ure", "ing", "ed", "s"]
                .iter()
                .find(|ending| starts(end, ending))
            {
                end += ending.len();
            }
            let begins = match at.checked_sub(1).map(|before| bytes[before]) {
                None => true,
                Some(before) if !in_name(before) => true,
                Some(before) => {
                    bytes[at].is_ascii_uppercase()
                        && (before.is_ascii_lowercase() || before.is_ascii_digit())
                }
            };
            let ends = match bytes.get(end) {
                None => true,
                Some(b'.') => !bytes.get(end + 1).is_some_and(u8::is_ascii_alphanumeric),
                Some(after) => !in_name(*after),
            };
            if !begins || !ends {
                continue;
            }
            if at == 0 || bytes.get(end) == Some(&b':') {
                return Some(Said::Reports);
            }
            found = Some(Said::Names);
        }
    }
    found
}

fn in_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether `line` is a program speaking for itself, as in `sed: 1: ...` or
/// `/bin/sh: line 1: ...`.
fn speaks(line: &str, programs: &[&str]) -> bool {
    let Some((speaker, rest)) = line.split_once(':') else {
        return false;
    };
    if speaker.is_empty() || rest.is_empty() || speaker.contains([' ', '\t']) {
        return false;
    }
    let name = speaker.rsplit('/').next().unwrap_or(speaker);
    ["sh", "bash", "zsh", "dash", "ksh"].contains(&name) || programs.contains(&name)
}

/// The words of the heading of the list the output ends with, without its
/// colon. Two lines or more stand under it, none of them ends a sentence, and
/// it reads like neither code nor a key: not indented, nothing indented right
/// under it, and no `(` or `=` in it.
fn list_heading(text: &str) -> Option<&str> {
    let mut under = 0;
    let mut indented_under = false;
    for line in text.split('\n').rev() {
        let plain = without_escapes(line);
        let shown = plain.trim_end_matches([' ', '\t', '\r']);
        let Some(last) = shown.chars().last().filter(|_| !shown.trim().is_empty()) else {
            continue;
        };
        let indented = shown.starts_with([' ', '\t']);
        if under >= 2 && !indented_under && last == ':' && !indented && !shown.contains(['(', '='])
        {
            let words = line.trim_end_matches([' ', '\t', '\r']);
            let words = words.rsplit_once(':').map_or(words, |(words, _)| words);
            if !without_escapes(words).trim().is_empty() {
                return Some(words);
            }
        }
        if ".!?".contains(last) {
            return None;
        }
        under += 1;
        indented_under = indented;
    }
    None
}

/// An error line's message, without the words before it that say who spoke
/// and where: `src/main.zig:3:5: error: expected type` is `expected type`, and
/// `ls: missing-file: No such file or directory` is its last part.
fn message(line: &str) -> &str {
    let mut rest = line.trim_matches([' ', '\t']);
    if let Some(after) = after_error_label(rest) {
        rest = after;
    }
    while let Some((speaker, after)) = rest.split_once(": ") {
        let after = after.trim_start_matches([' ', '\t']);
        // A word before text with no space is the message's own, as in
        // `KeyError: 'key'`.
        if speaker.is_empty() || speaker.contains([' ', '\t']) || !after.contains([' ', '\t']) {
            break;
        }
        rest = after;
    }
    rest
}

/// The text after the first `error` or `fatal` that starts the line or a part
/// of it, with its code, as in `error[E0308]: ` and `error TS2554: `.
fn after_error_label(line: &str) -> Option<&str> {
    let lower = line.to_ascii_lowercase();
    ["error", "fatal"].iter().find_map(|label| {
        lower.match_indices(label).find_map(|(at, _)| {
            let before = &line[..at];
            if !(at == 0 || before.ends_with(": ") || before.ends_with(" - ")) {
                return None;
            }
            let mut rest = &line[at + label.len()..];
            if rest.starts_with('[') {
                rest = &rest[rest.find(']')? + 1..];
            } else if let Some(code) = rest.strip_prefix(' ') {
                let end = code.bytes().take_while(|byte| in_name(*byte)).count();
                if end > 0 && code[end..].starts_with(": ") {
                    rest = &code[end..];
                }
            }
            let message = rest.strip_prefix(": ")?.trim_start_matches([' ', '\t']);
            (!message.is_empty()).then_some(message)
        })
    })
}

fn first_line(text: &str) -> Option<&str> {
    lines(text).next()
}

/// The first sentence of an error, which says what went wrong. What follows
/// it, such as how to try again, is for the model.
fn first_sentence(text: &str) -> &str {
    let end = text
        .match_indices(['.', '!', '?'])
        .find(|(at, _)| text[at + 1..].starts_with(' '));
    match end {
        Some((at, _)) => &text[..at],
        None => text.trim_end_matches('.'),
    }
}

/// `text` on one line: no escape sequence and no control, each run of blanks
/// one space, and `…` where `max` bytes cut it. A mark a terminal obeys that is
/// no control is left for the channel to spell.
fn one_line(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for character in without_escapes(text).chars() {
        if character == ' ' || character.is_ascii_control() {
            space = !out.is_empty();
            continue;
        }
        if out.len() + usize::from(space) + character.len_utf8() > max {
            out.push('\u{2026}');
            break;
        }
        if std::mem::take(&mut space) {
            out.push(' ');
        }
        out.push(character);
    }
    out
}

/// `text` without its escape sequences: a CSI to its final byte, a string
/// (`OSC`, `DCS`, ...) to its terminator, and `ESC` with what it introduces.
fn without_escapes(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\u{1b}') {
        return text.into();
    }
    let mut out = String::new();
    let mut letters = text.chars().peekable();
    while let Some(letter) = letters.next() {
        if letter != '\u{1b}' {
            out.push(letter);
            continue;
        }
        match letters.next() {
            Some('[') => {
                for inside in letters.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&inside) {
                        break;
                    }
                }
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(inside) = letters.next() {
                    if inside == '\u{7}' {
                        break;
                    }
                    if inside == '\u{1b}' {
                        letters.next_if_eq(&'\\');
                        break;
                    }
                }
            }
            // `ESC ( B`: what stands between comes first, then one byte.
            Some(between) if (' '..='/').contains(&between) => {
                while letters.next_if(|next| (' '..='/').contains(next)).is_some() {}
                letters.next();
            }
            _ => {}
        }
    }
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_commands_reason_is_the_error_it_reports_and_not_code_it_printed() {
        let printed_code = "const terminal_action_field_error_code = \"invalid_action_fields\";\n    \
            const error_value = switch (root.get(\"error\") orelse return null) {\n        \
            error.OutOfMemory => error.OutOfMemory,\n....\nsed: 1: \",12p\n\": invalid command code ,\n";
        for (text, programs, expected) in [
            (printed_code, &["sed", "echo"][..], "sed: 1: \",12p"),
            // The first line that reports wins, before a program's summary.
            (
                "cc -c main.c\nsrc/main.c:3: error: bad type\nmake: *** [build] Error 2",
                &["make"],
                "src/main.c:3: error: bad type",
            ),
            (
                "running 4 tests\n FAIL  quits on click\nError: Test timed out.",
                &["sh"],
                "FAIL  quits on click",
            ),
            (
                "Traceback (most recent call last):\n  File \"x.py\", line 1\njson.decoder.JSONDecodeError: Expecting value",
                &["python3"],
                "json.decoder.JSONDecodeError: Expecting value",
            ),
            // The shell speaks for a command it could not find.
            (
                "checking\n/bin/sh: line 1: nope: command not found",
                &["nope"],
                "/bin/sh: line 1: nope: command not found",
            ),
            // A word that only names a failure counts when nothing reports.
            ("ran 5 tests\n2 tests failed\ndone in 3s", &["sh"], "2 tests failed"),
            ("error_code = 1\nErrorSet.read\ndone", &[], "done"),
            ("boom\nerr\n", &["echo"], "err"),
        ] {
            assert_eq!(verdict(text, programs), Some(expected), "{text}");
        }
        assert_eq!(verdict(" \n\t\n", &[]), None);
    }

    #[test]
    fn a_failed_command_that_reports_nothing_says_the_heading_of_its_list() {
        for (text, expected) in [
            ("staged: 58\nleft over: 0\nTracked personal paths found:\nsrc/a.zig:172: x(\nsrc/b.zig:3: y(\n", "Tracked personal paths found"),
            // A colour on it counts for nothing.
            ("\u{1b}[31mUnformatted files:\u{1b}[0m\na.rs\nb.rs\n", "\u{1b}[31mUnformatted files"),
            // One line under it is no list, and a sentence at the end is the
            // reason.
            ("Found:\na.rs\n", "a.rs"),
            ("Unformatted files:\na.rs\nb.rs\n2 files need formatting.\n", "2 files need formatting."),
            // Code and keys head nothing.
            ("if (x):\na\nb\n", "b"),
            ("Options:\n  --a\n  --b\n", "--b"),
            ("  nested:\na\nb\n", "b"),
        ] {
            assert_eq!(verdict(text, &[]), Some(expected), "{text}");
        }
        // An error line, a program's own line and a named failure come first.
        let list = "Paths found:\na\nb\n";
        assert_eq!(
            verdict(&format!("{list}error: no\n"), &[]),
            Some("error: no")
        );
        assert_eq!(
            verdict(&format!("git: bad\n{list}"), &["git"]),
            Some("git: bad")
        );
        assert_eq!(
            verdict(&format!("2 tests failed\n{list}"), &[]),
            Some("2 tests failed")
        );
    }

    #[test]
    fn a_reason_is_the_message_alone() {
        for (line, expected) in [
            (
                "ls: missing-file: No such file or directory",
                "No such file or directory",
            ),
            ("src/main.zig:3:5: error: expected type", "expected type"),
            ("ValueError: bad value", "bad value"),
            (
                "json.decoder.JSONDecodeError: Expecting value",
                "Expecting value",
            ),
            ("error[E0308]: mismatched types", "mismatched types"),
            (
                "src/main.ts:14:15 - error TS2554: Expected 1 arguments, but got 3.",
                "Expected 1 arguments, but got 3.",
            ),
            ("error: could not compile `app`", "could not compile `app`"),
            // A name that holds `error` is no label.
            ("terminal_error: 1 = 1", "1 = 1"),
            // A word before text with no space is part of the message.
            ("./main.go:5:2: undefined: foo", "undefined: foo"),
            ("KeyError: 'missing_key'", "KeyError: 'missing_key'"),
            (
                "error: \u{6587}\u{4ef6}\u{4e0d}\u{5b58}\u{5728}: \u{627e}\u{4e0d}\u{5230}",
                "\u{6587}\u{4ef6}\u{4e0d}\u{5b58}\u{5728}: \u{627e}\u{4e0d}\u{5230}",
            ),
            // `error` inside a message is no label.
            (
                "RuntimeError: connection error: timeout",
                "connection error: timeout",
            ),
            ("warning: x; error: y", "x; error: y"),
            ("Error: Test timed out.", "Test timed out."),
            // A word with a space before `: ` is part of the message.
            (
                "fatal: not a git repository (or any of the parent directories): .git",
                "not a git repository (or any of the parent directories): .git",
            ),
            (
                "ls: cannot access 'missing-file': No such file or directory",
                "cannot access 'missing-file': No such file or directory",
            ),
            ("FAIL  quits on click", "FAIL  quits on click"),
            ("2 tests failed", "2 tests failed"),
            ("error:", "error:"),
        ] {
            assert_eq!(message(line), expected, "{line}");
        }
    }

    #[test]
    fn a_reason_is_one_bounded_line_with_no_escape_in_it() {
        assert_eq!(one_line("a\u{1b}[31mb\u{1b}[0m  c\r\n\td", 160), "ab c d");
        assert_eq!(
            one_line(
                "\u{1b}(Bx\u{1b}]8;;https://e.x\u{1b}\\y\u{1b}]0;t\u{7}z",
                160
            ),
            "xyz"
        );
        assert_eq!(
            one_line(&"\u{e9}".repeat(400), 160),
            "\u{e9}".repeat(80) + "\u{2026}"
        );
        assert_eq!(one_line(&"a".repeat(160), 160), "a".repeat(160));
        // A character that does not fit whole is not begun.
        assert_eq!(
            one_line(&"\u{20ac}".repeat(54), 160),
            "\u{20ac}".repeat(53) + "\u{2026}"
        );
        assert_eq!(one_line("\u{1b}", 160), "");
    }

    #[test]
    fn each_kind_of_call_says_why_in_its_own_way() {
        use serde_json::json;
        let command = crate::tools::terminal::TERMINAL
            .shown(&json!({"action": "exec", "command": "ls no && echo x"}));
        let framed = |status: &str, out: &str, err: &str| {
            format!(
                "<command>ls no</command>\n<cwd>.</cwd>\n{status}\n<stdout>\n{out}</stdout>\n<stderr>\n{err}</stderr>\n"
            )
        };
        let exited = framed(
            "<exit_code>1</exit_code>",
            "",
            "ls: no: No such file &lt;or&gt; directory\n",
        );
        assert_eq!(
            reason(&command, true, Outcome::Exited(1), &exited).as_deref(),
            Some("No such file <or> directory")
        );
        assert_eq!(reason(&command, true, Outcome::Exited(0), &exited), None);
        let quiet = framed("<exit_code>1</exit_code>", "", "");
        assert_eq!(reason(&command, true, Outcome::Exited(1), &quiet), None);
        let slow = framed("<timed_out/>", "started\n", "");
        assert_eq!(
            reason(&command, false, Outcome::TimedOut, &slow).as_deref(),
            Some("started")
        );
        // A refusal is the row's own word.
        assert_eq!(reason(&command, false, Outcome::Denied, "no"), None);

        let edit = crate::tools::mutate::EDIT_FILE
            .shown(&json!({"path": "a", "old_string": "x", "new_string": "y"}));
        for (output, expected) in [
            ("edit_file made no change: old_string was not found in `b.txt`", "text not found"),
            ("edit_file made no change: old_string appears 12 times in `b.txt`; include more", "text found 12 times"),
            ("edit_file refuses `result` of 9 bytes; one change may carry at most 4 bytes", "file too large"),
            ("edit_file will not replace `b.txt` because this session has not read it; call read_file on it first", "not read yet"),
            ("write_file failed: cannot rename: Permission denied (os error 13)", "cannot rename: Permission denied (os error 13)"),
            ("", ""),
        ] {
            let expected = Some(expected.to_string()).filter(|words| !words.is_empty());
            assert_eq!(reason(&edit, false, Outcome::Finished, output), expected, "{output}");
        }

        let read = crate::tools::read::READ_FILE.shown(&json!({"path": "a"}));
        assert_eq!(
            reason(
                &read,
                false,
                Outcome::Finished,
                "\nPath not found: a. Try glob_files.\nmore"
            )
            .as_deref(),
            Some("Path not found: a")
        );
        // A failure written for the model, in fields, is no sentence of a row.
        let fields = crate::tools::spec::execution_failure(
            "read_file",
            "read_file requires a regular file",
            &[("path", "src")],
            None,
        );
        for shown in [&read, &edit] {
            assert_eq!(reason(shown, false, Outcome::Finished, &fields), None);
        }
        let mcp = crate::tools::mcp::shown("mcp_fixture_echo");
        let answer = r#"{"server":"fixture","tool":"mcp_fixture_echo","result":{"content":[{"type":"text","text":"no such channel"}],"isError":true}}"#;
        assert_eq!(
            reason(&mcp, false, Outcome::Finished, answer).as_deref(),
            Some("no such channel")
        );
    }
}
