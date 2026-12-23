//! What the text not finished yet shows while it streams
//! ([`MarkdownProcessor::unfinished`]): the `.live` cases of upstream's
//! presenter tests (`live_open_cases`,
//! `assistant_presentation.zig:6699-6744@v0.0.21`) with their inputs and
//! visible text unchanged, and the three things a preview must never do --
//! change what is committed, show a raw mark, show a block that is held.

use crate::markdown::{ansi, theme, Event, MarkdownProcessor};

/// The text a reader sees of `styled`, every sequence in it whole.
fn visible(styled: &str) -> String {
    let mut out = String::new();
    let mut rest = styled;
    while let Some(at) = rest.find('\u{1b}') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = if rest.starts_with("\u{1b}[") {
            rest.find('m').map(|at| at + 1)
        } else {
            assert!(rest.starts_with("\u{1b}]8;"), "a colour or a link");
            rest.find("\u{1b}\\").map(|at| at + 2)
        };
        rest = &rest[end.expect("a whole sequence")..];
    }
    out + rest
}

fn shows(source: &str) -> String {
    let mut processor = MarkdownProcessor::new();
    assert!(processor.feed(source).is_empty(), "{source:?} is one line");
    processor.unfinished()
}

/// What an unfinished line shows: the source so far, its visible text, a run
/// that must be in it with its style, and the rule.
const OPEN_LINES: &[(&str, &str, &str, &str)] = &[
    ("", "", "", "nothing"),
    ("read", "read", "", "a partial word shows at once"),
    ("reading", "reading", "", "and grows into the word"),
    (
        "I will check the project files before running the tests.",
        "I will check the project files before running the tests.",
        "",
        "ten plain words show together",
    ),
    (
        "I will check the project files before running **the tests.**",
        "I will check the project files before running the tests.",
        "\x1b[1mthe tests.\x1b[22m",
        "a closed bold at the end is bold",
    ),
    (
        "Text with **bold",
        "Text with bold",
        "\x1b[1mbold\x1b[22m",
        "an unclosed bold is bold",
    ),
    (
        "**incomplete",
        "incomplete",
        "\x1b[1mincomplete\x1b[22m",
        "and at the start of the line",
    ),
    (
        "**bold1** and **bold2**",
        "bold1 and bold2",
        "\x1b[1mbold2\x1b[22m",
        "a closed bold at the end",
    ),
    (
        "**first** and **second",
        "first and second",
        "\x1b[1msecond\x1b[22m",
        "a closed one and an open one",
    ),
    (
        "**bold text*",
        "bold text",
        "",
        "half a closer shows no mark",
    ),
    (
        "Text with `code",
        "Text with code",
        "CODEcode",
        "an unclosed code span is code",
    ),
    (
        "Text with `inline code`",
        "Text with inline code",
        "CODEinline code",
        "a closed one is",
    ),
    (
        "Text with __strong",
        "Text with strong",
        "\x1b[1mstrong\x1b[22m",
        "an unclosed strong",
    ),
    (
        "Text with *italic",
        "Text with italic",
        "\x1b[3mitalic\x1b[23m",
        "an unclosed italic",
    ),
    (
        "~~strikethrough~~",
        "strikethrough",
        "\x1b[9mstrikethrough\x1b[29m",
        "a closed strike",
    ),
    (
        "Text with ~~strike",
        "Text with strike",
        "\x1b[9mstrike\x1b[29m",
        "an unclosed strike",
    ),
    (
        "~~strike text~",
        "strike text",
        "\x1b[9mstrike text",
        "half a closing strike",
    ),
    (
        "***first*** and ***second",
        "first and second",
        "\x1b[1msecond",
        "bold and italic at once",
    ),
    (
        "Check out [this lin",
        "Check out this lin",
        "",
        "an unfinished link shows its text",
    ),
    ("![alt", "alt", "", "an unfinished image its description"),
    (
        "[w](https://en.wikipedia.org/wiki/Foo_(bar",
        "w",
        "",
        "an unfinished address shows no address",
    ),
    (
        "[w](https://en.wikipedia.org/wiki/Foo_(bar))",
        "w",
        "",
        "a finished one is a link",
    ),
    ("snake_case_name", "snake_case_name", "", "a name is a name"),
    ("* Single item", "\u{2022} Single item", "", "a list item"),
    ("# **Head", "Head", "", "a heading without its marks"),
    (
        "> **quote",
        "\u{2502} quote",
        "\x1b[1mquote\x1b[22m",
        "a quote",
    ),
    ("-", "", "", "a mark alone decides nothing yet"),
    ("1.", "", "", "nor a list's number"),
    ("|", "", "", "nor a pipe"),
    ("```", "", "", "nor a fence"),
    ("```sh", "", "", "a fence's word is not text"),
    ("```code```", "", "", "a fence line while it is open"),
    (
        "hello~",
        "hello",
        "",
        "a tilde at the end may be half a mark",
    ),
    ("trailing mark *", "trailing mark ", "", "so may a star"),
    ("Price is 5 _", "Price is 5 ", "", "and an underscore"),
    ("Text with **", "Text with ", "", "a mark with no text"),
    (
        "**bold \\",
        "bold ",
        "\x1b[1mbold ",
        "a backslash waits for what it escapes",
    ),
    // This port's own: a line of digits may be a list's number, and a number
    // shown, taken away at its dot and shown again moves the composer twice.
    ("12", "", "", "a number that may begin a list"),
    ("12 items", "12 items", "", "a number that did not"),
    ("2024 was", "2024 was", "", "nor a year"),
];

#[test]
fn an_unfinished_line_shows_what_arrived_with_its_formatting() {
    let code = MarkdownProcessor::new()
        .styles()
        .inline_code_open()
        .to_string();
    for (source, wanted, styled, rule) in OPEN_LINES {
        let shown = shows(source);
        assert_eq!(visible(&shown), *wanted, "{rule}: {source:?} -> {shown:?}");
        let styled = styled.replace("CODE", &code);
        assert!(shown.contains(&styled), "{rule}: {source:?} -> {shown:?}");
    }
}

/// Replies of every construct the presenter knows, upstream's `preview_docs`
/// and `open_line_documents` among them.
const REPLIES: &[&str] = &[
    "Streaming **bold words** and `inline code` with a [link](https://example.com) here.\n\n## Heading\n\n- item one\n- item two\n\n```zig\nconst x = 1;\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nTitle line\n===\n\nEnd *italic* text.\n",
    "Workspace *overview*\n===\nInstallation **guide**\n---\n\n---\n",
    "Status\n: **Running**\n: second definition\n",
    "A claim[^1] here and[^b].\n\n[^1]: the **body** of the note\n[^b]: and `another`\n",
    "````md\n```zig\ninner\n```\n````\nafter\n",
    "> ## Note\n> - one\n> 2. two\n> - [x] done\n> plain\nlazy **line**\n",
    "1. step\n   ```sh\n   ls -la\n     nested\n   ```\n- next\n",
    "**outer __inner__ suffix** __outer **inner** suffix__\n",
    "## Run ``**raw**`` now\n",
    "![](https://example.com/diagram.png)\nsee <https://example.com/docs> and <dev@example.com>\n",
    "Before table.\n| Name | Age |\n|------|-----|\n| Ana  | 30  |\nAfter **table**.\n",
    "Use `a || b` when the left side may be null.\nThen `c || d` falls back too.\nLast line.\n",
    "Steps:\n\n1. Build the binary\n2. Run the tests\n10. Ship it with a longer line of text\n   and a **second** line\n",
    "- Outer one\n  - Inner two with `code` inside\n    1. Deep ordered\n- [ ] open task\n- [x] done task\n",
    "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}\u{3067}\u{3059}\u{3002}**\u{592a}\u{5b57}**\u{3068}`\u{30b3}\u{30fc}\u{30c9}`\u{3002}\n",
    "See [docs](https://fx.sh \"a) b\") now and [x](<https://fx.sh/a b>) too.\na \\[see https://fx.sh ](bad) end\n",
    "    indented one\n    indented two\n\nText \\* with escapes &amp; entities\r\nand a CRLF line\r\n",
];

fn finished(processor: &MarkdownProcessor) -> Vec<Event> {
    processor.clone().finish()
}

#[test]
fn a_preview_changes_nothing_that_is_committed() {
    for reply in REPLIES {
        let mut whole = MarkdownProcessor::new();
        let mut looked_at = MarkdownProcessor::new();
        for (at, character) in reply.char_indices() {
            let chunk = &reply[at..at + character.len_utf8()];
            assert_eq!(
                looked_at.feed(chunk),
                whole.feed(chunk),
                "{reply:?} at {at}"
            );
            looked_at.unfinished();
            assert_eq!(finished(&looked_at), finished(&whole), "{reply:?} at {at}");
            assert_eq!(looked_at.next_link_id(), whole.next_link_id());
        }
        assert_eq!(looked_at.finish(), whole.finish());
    }
}

#[test]
fn a_preview_shows_no_raw_mark_and_no_half_escape() {
    // The marks these replies write as marks; the ones they quote -- `**raw**`
    // in a code span, an escaped bracket -- are text.
    for reply in REPLIES
        .iter()
        .filter(|reply| !reply.contains("**raw**") && !reply.contains("\\["))
    {
        let mut processor = MarkdownProcessor::new();
        for (at, character) in reply.char_indices() {
            processor.feed(&reply[at..at + character.len_utf8()]);
            let styled = processor.unfinished();
            // `visible` fails on a sequence that is not whole.
            let shown = visible(&styled);
            for mark in ["**", "__", "`", "](", "~~", "# ", "[ ]", "---", "==="] {
                assert!(!shown.contains(mark), "{reply:?} at {at} shows {shown:?}");
            }
        }
    }
}

#[test]
fn a_table_a_panel_and_a_rule_show_nothing_until_they_are_whole() {
    let mut processor = MarkdownProcessor::new();
    processor.feed("Text.\n\n");
    for piece in [
        "| A",
        " | B |",
        "\n",
        "| -",
        "-- | --- |",
        "\n",
        "| 1 | 2",
        " |\n",
    ] {
        processor.feed(piece);
        assert_eq!(processor.unfinished(), "", "after {piece:?} of a table");
    }
    assert!(matches!(processor.feed("\n")[0], Event::Table(_)));
    for piece in ["``", "`ru", "st\n", "let a", " = 1;\n", "``", "`"] {
        processor.feed(piece);
        assert_eq!(processor.unfinished(), "", "after {piece:?} of a panel");
    }
    assert!(matches!(processor.feed("\n")[0], Event::CodeBlock(_)));
    processor.feed("\n--");
    processor.feed("-");
    assert_eq!(processor.unfinished(), "", "a rule");
}

#[test]
fn a_finished_line_a_later_one_may_still_change_is_shown() {
    let mut processor = MarkdownProcessor::new();
    // A title an underline may follow, and a line with a pipe in it that no
    // table has claimed: both are held, and both have been read.
    assert!(processor.feed("A title\n").is_empty());
    assert_eq!(processor.unfinished(), "A title\n");
    processor.feed("==");
    assert_eq!(processor.unfinished(), "A title\n");
    processor.feed("=\n");
    assert_eq!(processor.unfinished(), "");
    assert!(processor.feed("Use `a | b` for OR.\n").is_empty());
    assert_eq!(visible(&processor.unfinished()), "Use a | b for OR.\n");
    processor.feed("Then **this");
    assert_eq!(
        visible(&processor.unfinished()),
        "Use a | b for OR.\nThen this"
    );
}

#[test]
fn a_whole_line_shows_as_it_will_be_committed() {
    // So a line that ends is written over with the cells already there.
    for reply in REPLIES {
        for line in reply.split('\n').filter(|line| !line.is_empty()) {
            let mut processor = MarkdownProcessor::new();
            processor.feed(line);
            let shown = processor.unfinished();
            let Some(Event::Text(text)) = finished(&processor).into_iter().next() else {
                continue;
            };
            if shown.is_empty() || text.contains("**") || line.ends_with('\r') {
                continue;
            }
            assert_eq!(shown, text, "{line:?}");
        }
    }
}

#[test]
fn a_preview_is_drawn_in_the_presenters_own_palette() {
    let mut processor = MarkdownProcessor::with_styles(ansi::Styles::new(theme::builtin(true)));
    processor.feed("some `code");
    let open = processor.styles().inline_code_open().to_string();
    assert!(processor.unfinished().contains(&format!("{open}code")));
}
