//! An MCP tool in the words a row says it in: its server once, with its first
//! letter in upper case, then what the tool does -- `Slack to read thread` for
//! slack's `slack_read_thread` -- and never the name the model calls it by
//! (`vercel-labs/fx@v0.0.21 src/core/mcp/tool_words.zig`).
//!
//! The words come from the server's and the tool's own names while the call's
//! server is there to ask, and otherwise from the alias the model used
//! ([`super::names`]): a resumed session has the alias and, in the call's
//! result, the server. An alias alone can spell two different tools, and then
//! the row says [`UNNAMED`] rather than the wrong one.
//!
//! Every name here is a server's or a model's, so each is written by
//! [`super::terminal_safe`].

use super::terminal_safe;

/// A tool whose server or name is not sure.
const UNNAMED: &str = "an MCP tool";

const PREFIX: &str = "mcp_";

/// The longest alias. One this long may have lost the end of its tool's name
/// (`super::names`).
const ALIAS_BYTES: usize = 64;

/// How a call stands, for the words before the tool's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stand {
    Preparing,
    Running,
    Done,
    Failed,
    Cancelled,
    Denied,
}

/// The verbs a tool's name can start with, as a row says each.
const VERBS: [(&str, &str, &str); 10] = [
    ("load", "Loading", "Loaded"),
    ("reload", "Reloading", "Reloaded"),
    ("search", "Searching", "Searched"),
    ("list", "Listing", "Listed"),
    ("read", "Reading", "Read"),
    ("get", "Getting", "Got"),
    ("send", "Sending", "Sent"),
    ("create", "Creating", "Created"),
    ("update", "Updating", "Updated"),
    ("delete", "Deleting", "Deleted"),
];

/// What the row of a call to `tool` on `server` names, never empty.
pub fn named(server: &str, tool: &str) -> Option<String> {
    (!server.is_empty())
        .then(|| phrase(server, without_server(tool, server)))
        .flatten()
}

/// What the row of a call to `alias` names, with `server` the one its result
/// says it ran on, when one does.
pub fn guessed(alias: &str, server: Option<&str>) -> String {
    let parts = alias_parts(alias, server.unwrap_or_default());
    parts
        .and_then(|(server, tool)| phrase(server, tool))
        .unwrap_or_else(|| UNNAMED.to_string())
}

/// `words` with what the call does in front: `Read Slack thread` for
/// `Slack to read thread`, and `Used Fixture to echo` where the tool's first
/// word is no verb a row knows (`mcpCallLine`, `vercel-labs/fx@v0.0.21
/// src/core/tooling/tool_presentation.zig:2069-2093`).
pub fn line(stand: Stand, words: &str) -> String {
    let verb = words.split_once(" to ").and_then(|(server, tool)| {
        // A name can hold ` to ` itself, and the split is never guessed.
        if tool.contains(" to ") {
            return None;
        }
        let (first, rest) = tool.split_at(tool.find(' ').unwrap_or(tool.len()));
        let verb = VERBS.iter().find(|(base, _, _)| *base == first)?;
        Some((*verb, format!("{server}{rest}")))
    });
    let lower = |word: &str| word[..1].to_ascii_lowercase() + &word[1..];
    match (stand, verb) {
        (Stand::Preparing, _) => format!("Preparing to use {words}"),
        (Stand::Denied, _) => format!("Didn't use {words}"),
        (Stand::Running, Some(((_, active, _), target))) => format!("{active} {target}"),
        (Stand::Done, Some(((_, _, done), target))) => format!("{done} {target}"),
        (Stand::Failed, Some(((base, _, _), target))) => format!("Couldn't {base} {target}"),
        (Stand::Cancelled, Some(((_, active, _), target))) => {
            format!("Cancelled {} {target}", lower(active))
        }
        (Stand::Running, None) => format!("Using {words}"),
        (Stand::Done, None) => format!("Used {words}"),
        (Stand::Failed, None) => format!("Couldn't use {words}"),
        (Stand::Cancelled, None) => format!("Cancelled using {words}"),
    }
}

/// `words` for the tool itself, which was not called: `Fixture echo tool`.
pub fn definition(words: &str) -> String {
    match words.split_once(" to ") {
        Some((_, tool)) if tool.contains(" to ") => words.to_string(),
        Some((server, "search messages")) => format!("{server} message search"),
        Some((server, tool)) => format!("{server} {tool} tool"),
        None => words.to_string(),
    }
}

fn phrase(server: &str, tool: &str) -> Option<String> {
    let words = tool_words(tool);
    if words.is_empty() {
        return None;
    }
    let mut letters = server.chars();
    let first = letters.next()?.to_ascii_uppercase();
    let server = format!("{first}{}", letters.as_str());
    Some(format!(
        "{} to {}",
        terminal_safe(&server),
        terminal_safe(&words)
    ))
}

/// The server and the tool `alias` spells, when it can be no other server's
/// tool: `server` says where its name ends, and without one only an alias of
/// two parts does.
fn alias_parts<'a>(alias: &'a str, server: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = alias.strip_prefix(PREFIX)?;
    let hint = segment(server);
    let known = follows(rest, &hint).is_some();
    let spelled = match known {
        true => hint.as_str(),
        false => rest.split_once('_')?.0,
    };
    let tool = follows(rest, spelled)?;
    let certain = known || rest.matches('_').count() == 1;
    (certain && alias.len() < ALIAS_BYTES).then(|| {
        let shown = if known {
            server
        } else {
            &rest[..spelled.len()]
        };
        (shown, follows(tool, spelled).unwrap_or(tool))
    })
}

/// What comes after `segment` and a `_` in `text`, when something does.
fn follows<'a>(text: &'a str, segment: &str) -> Option<&'a str> {
    if segment.is_empty() {
        return None;
    }
    text.strip_prefix(segment)?
        .strip_prefix('_')
        .filter(|rest| !rest.is_empty())
}

/// `name` as an alias spells it.
fn segment(name: &str) -> String {
    name.bytes().map(alias_letter).collect()
}

fn alias_letter(byte: u8) -> char {
    match byte {
        b'_' | b'-' => byte as char,
        _ if byte.is_ascii_alphanumeric() => byte as char,
        _ => '_',
    }
}

/// `tool` without its repeat of `server`'s name, as many tools have one.
fn without_server<'a>(tool: &'a str, server: &str) -> &'a str {
    let len = server.len();
    let (Some(start), Some(rest)) = (tool.get(..len), tool.get(len..)) else {
        return tool;
    };
    match rest.strip_prefix('_') {
        Some(rest) if !rest.is_empty() && segment(start).eq_ignore_ascii_case(&segment(server)) => {
            rest
        }
        _ => tool,
    }
}

/// A tool's name as lower-case words: `read thread` for `read_thread`, `get
/// issue` for `getIssue`, `get http status` for `getHTTPStatus`.
fn tool_words(name: &str) -> String {
    let letters: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (index, &letter) in letters.iter().enumerate() {
        let before = index.checked_sub(1).map(|at| letters[at]);
        let starts = letter.is_ascii_uppercase()
            && before.is_some_and(|before| {
                before.is_ascii_lowercase()
                    || before.is_ascii_digit()
                    || (before.is_ascii_uppercase()
                        && letters.get(index + 1).is_some_and(char::is_ascii_lowercase))
            });
        if (letter == '_' || starts) && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        if letter != '_' {
            out.push(letter.to_ascii_lowercase());
        }
    }
    out.trim_end_matches(' ').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tools_own_names_read_as_words_whatever_the_alias_spells() {
        for (server, tool, words) in [
            ("fixture", "echo", "Fixture to echo"),
            // A server whose name has a `_` or a space.
            ("my_srv", "echo", "My_srv to echo"),
            ("Team notes", "echo", "Team notes to echo"),
            ("\u{fc}n\u{ef}", "echo", "\u{fc}n\u{ef} to echo"),
            ("fixture", "caf\u{e9}_list", "Fixture to caf\u{e9} list"),
            ("a", "b_c", "A to b c"),
            // Every way a name joins its words.
            ("linear", "getIssue", "Linear to get issue"),
            ("web", "getHTTPStatus", "Web to get http status"),
            ("web", "list__v2_items_", "Web to list v2 items"),
            ("web", "take-screenshot", "Web to take-screenshot"),
            // A name the terminal would act on shows escaped.
            (
                "bad\u{1b}]0;PWN\u{7}srv",
                "echo",
                "Bad\\x1b]0;PWN\\x07srv to echo",
            ),
            (
                "fixture",
                "ec\u{7}ho\u{202e}",
                "Fixture to ec\\x07ho\\u{202e}",
            ),
            // The tool repeats its server's name.
            ("fixture", "fixture_list_items", "Fixture to list items"),
            ("Team notes", "team_notes_search", "Team notes to search"),
            ("fixture", "fixture", "Fixture to fixture"),
            ("1password", "item2Get_v3", "1password to item2 get v3"),
        ] {
            assert_eq!(
                named(server, tool).as_deref(),
                Some(words),
                "{server} {tool}"
            );
        }
        assert_eq!(named("", "echo"), None);
        assert_eq!(named("fixture", "_"), None);
    }

    #[test]
    fn an_alias_names_a_tool_only_when_it_can_be_no_other() {
        for (alias, server, words) in [
            ("mcp_linear_getIssue", None, "Linear to get issue"),
            (
                "mcp_slack_slack_read_thread",
                Some("slack"),
                "Slack to read thread",
            ),
            (
                "mcp_chrome-devtools_take_screenshot",
                Some("chrome-devtools"),
                "Chrome-devtools to take screenshot",
            ),
            // Only the server says where its own name ends.
            (
                "mcp_team_notes_search",
                Some("team notes"),
                "Team notes to search",
            ),
            ("mcp_my_srv_echo", Some("my_srv"), "My_srv to echo"),
            ("mcp_my_srv_echo", None, UNNAMED),
            (
                "mcp_bad_name_search",
                Some("bad\u{1b}name"),
                "Bad\\x1bname to search",
            ),
            // Cut at the length limit, it may have lost the tool's end.
            (
                "mcp_slack_list_every_channel_message_in_the_workspace_since_last",
                Some("slack"),
                UNNAMED,
            ),
            // It spells no server, or no tool.
            ("mcp__filesystem__read_text_file", None, UNNAMED),
            ("mcp___n___echo", None, UNNAMED),
            ("mcp_fixture_", None, UNNAMED),
            ("mcp_", None, UNNAMED),
            ("read_file", None, UNNAMED),
            ("mcp_s_\u{1b}[31mboom", None, "S to \\x1b[31mboom"),
            ("mcp_s_\u{9b}31mboom", None, "S to \\u{009b}31mboom"),
        ] {
            assert_eq!(guessed(alias, server), words, "{alias} {server:?}");
        }
    }

    #[test]
    fn a_row_says_the_tools_own_verb_when_it_has_one() {
        let rows = |words: &str| {
            [
                Stand::Preparing,
                Stand::Running,
                Stand::Done,
                Stand::Failed,
                Stand::Cancelled,
                Stand::Denied,
            ]
            .map(|stand| line(stand, words))
        };
        assert_eq!(
            rows("Slack to read thread"),
            [
                "Preparing to use Slack to read thread",
                "Reading Slack thread",
                "Read Slack thread",
                "Couldn't read Slack thread",
                "Cancelled reading Slack thread",
                "Didn't use Slack to read thread",
            ]
        );
        assert_eq!(
            rows("Fixture to echo"),
            [
                "Preparing to use Fixture to echo",
                "Using Fixture to echo",
                "Used Fixture to echo",
                "Couldn't use Fixture to echo",
                "Cancelled using Fixture to echo",
                "Didn't use Fixture to echo",
            ]
        );
        assert_eq!(line(Stand::Done, UNNAMED), "Used an MCP tool");
        assert_eq!(definition("Fixture to echo"), "Fixture echo tool");
        assert_eq!(
            definition("Slack to search messages"),
            "Slack message search"
        );
        assert_eq!(definition(UNNAMED), UNNAMED);
        // A server's name that holds ` to ` is not split.
        assert_eq!(
            line(Stand::Done, "Go to docs to read"),
            "Used Go to docs to read"
        );
    }
}
