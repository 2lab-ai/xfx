//! The slice of upstream's theme table the markdown presenter reads.
//!
//! Upstream keeps one process-wide active theme (`theme.zig:167-175`) that
//! core producers read through `current()`. Only the slots an answer is drawn
//! in reach this module, with the builtin values byte-for-byte
//! (`theme.zig:74-158`). Nothing in this module holds a global: the caller
//! owns a [`Theme`] and hands it to [`super::Styles`] or to
//! [`super::code_highlight::highlight`]. The TUI hands it one whose slots are
//! names rather than colours (`crate::tui`'s `theme::answer`).

use std::borrow::Cow;

/// The colours code highlighting paints with (`theme.zig:19-33`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxPalette {
    /// `syntax: false` in a native theme turns highlighting off; the
    /// highlighter then passes text through.
    pub enabled: bool,
    pub keyword_style: Cow<'static, str>,
    pub string_style: Cow<'static, str>,
    pub number_style: Cow<'static, str>,
    pub comment_style: Cow<'static, str>,
    /// Command words (the grammar's `variable.function`).
    pub function_style: Cow<'static, str>,
    /// `$VAR`, `${VAR}`, and `~` references.
    pub variable_style: Cow<'static, str>,
    /// `&&`, `|`, redirects, glob stars.
    pub operator_style: Cow<'static, str>,
    /// `true`, `null`, `None` and the like (`theme.zig:43-46@v0.0.21`).
    pub constant_style: Cow<'static, str>,
    /// A PascalCase name in code; empty leaves it plain, as do the two below
    /// (`theme.zig:47-55@v0.0.21`).
    pub type_style: Cow<'static, str>,
    /// Brackets, commas, semicolons, dots and colons in code.
    pub punctuation_style: Cow<'static, str>,
    /// A name called in code, `name(`.
    pub call_style: Cow<'static, str>,
}

/// The theme slots this module reads (a subset of `theme.zig:35-71`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: Cow<'static, str>,
    pub light: bool,
    pub inline_code_open: Cow<'static, str>,
    pub task_completed_open: Cow<'static, str>,
    pub link_style: Cow<'static, str>,
    /// The colour a heading, a quote's rail, a list marker and a rule take
    /// over their attributes. Empty keeps the attributes alone, as fx's own
    /// theme does (`theme.zig:89-93@v0.0.21`).
    pub heading_open: Cow<'static, str>,
    pub quote_open: Cow<'static, str>,
    pub list_marker_open: Cow<'static, str>,
    pub rule_open: Cow<'static, str>,
    /// The `+` and `-` lines of a diff in a code block: empty until a theme is
    /// picked (`render.zig:93-105`).
    pub added_marker_open: Cow<'static, str>,
    pub removed_marker_open: Cow<'static, str>,
    pub syntax: SyntaxPalette,
}

/// Upstream's dark builtin (`theme.zig:74-115`).
pub const FX_DARK: Theme = Theme {
    name: Cow::Borrowed("fx-dark"),
    light: false,
    // The theme's brightest neutral, as fx v0.0.16 has it (`5e32bce2`,
    // `theme.zig:102@481104fd`): 245 until then, the grey a tool call's
    // target and the status line are in.
    inline_code_open: Cow::Borrowed("\x1b[38;5;255m"),
    task_completed_open: Cow::Borrowed("\x1b[38;5;252m"),
    link_style: Cow::Borrowed("\x1b[38;5;75m"),
    heading_open: Cow::Borrowed(""),
    quote_open: Cow::Borrowed(""),
    list_marker_open: Cow::Borrowed(""),
    rule_open: Cow::Borrowed(""),
    added_marker_open: Cow::Borrowed(""),
    removed_marker_open: Cow::Borrowed(""),
    syntax: SyntaxPalette {
        enabled: true,
        keyword_style: Cow::Borrowed("\x1b[38;5;252m"),
        string_style: Cow::Borrowed("\x1b[38;5;250m"),
        number_style: Cow::Borrowed("\x1b[38;5;250m"),
        comment_style: Cow::Borrowed("\x1b[38;5;245m"),
        function_style: Cow::Borrowed("\x1b[38;5;252m"),
        variable_style: Cow::Borrowed("\x1b[38;5;252m"),
        operator_style: Cow::Borrowed("\x1b[38;5;252m"),
        constant_style: Cow::Borrowed("\x1b[38;5;250m"),
        type_style: Cow::Borrowed(""),
        punctuation_style: Cow::Borrowed(""),
        call_style: Cow::Borrowed(""),
    },
};

/// Upstream's light builtin (`theme.zig:117-158`).
pub const FX_LIGHT: Theme = Theme {
    name: Cow::Borrowed("fx-light"),
    light: true,
    // `theme.zig:145@481104fd` (247 until `5e32bce2`).
    inline_code_open: Cow::Borrowed("\x1b[38;5;235m"),
    task_completed_open: Cow::Borrowed("\x1b[38;5;238m"),
    link_style: Cow::Borrowed("\x1b[38;5;25m"),
    heading_open: Cow::Borrowed(""),
    quote_open: Cow::Borrowed(""),
    list_marker_open: Cow::Borrowed(""),
    rule_open: Cow::Borrowed(""),
    added_marker_open: Cow::Borrowed(""),
    removed_marker_open: Cow::Borrowed(""),
    syntax: SyntaxPalette {
        enabled: true,
        keyword_style: Cow::Borrowed("\x1b[38;5;238m"),
        string_style: Cow::Borrowed("\x1b[38;5;241m"),
        number_style: Cow::Borrowed("\x1b[38;5;241m"),
        comment_style: Cow::Borrowed("\x1b[38;5;243m"),
        function_style: Cow::Borrowed("\x1b[38;5;238m"),
        variable_style: Cow::Borrowed("\x1b[38;5;238m"),
        operator_style: Cow::Borrowed("\x1b[38;5;238m"),
        constant_style: Cow::Borrowed("\x1b[38;5;241m"),
        type_style: Cow::Borrowed(""),
        punctuation_style: Cow::Borrowed(""),
        call_style: Cow::Borrowed(""),
    },
};

/// The builtin theme for a background (`theme.zig:160-162`).
pub fn builtin(light: bool) -> Theme {
    if light {
        FX_LIGHT
    } else {
        FX_DARK
    }
}

/// True when an SGR open sets `param` ("1" bold, "3" italic, "48"
/// background), parsed from the parameter list rather than substring matched
/// (`theme.zig:327-356`). Handles slots built from several concatenated SGR
/// escapes.
pub fn sgr_has_param(open: &str, param: &str) -> bool {
    let mut rest = open;
    while let Some(start) = rest.find("\x1b[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('m') else {
            return false;
        };
        let mut parts = after[..end].split(';');
        let mut skip = 0usize;
        while let Some(part) = parts.next() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if part == "38" || part == "48" {
                if part == param {
                    return true;
                }
                // Colour introducer: 5;n consumes one parameter, 2;r;g;b
                // three, and so does the 9;n a slot's name is written as
                // (`crate::tui`'s `theme::Slot`). Skipping keeps them from
                // reading as bold/italic.
                let Some(mode) = parts.next() else {
                    break;
                };
                if mode == "2" {
                    skip = 3;
                } else if mode == "5" || mode == "9" {
                    skip = 1;
                }
                continue;
            }
            if part == param {
                return true;
            }
        }
        rest = &after[end + 1..];
    }
    false
}

/// The close that fully neutralizes an SGR open: always resets the
/// foreground, and resets background, bold, and italic only when the open set
/// them (`theme.zig:361-376`).
pub fn closing_for(open: &str) -> &'static str {
    let has_bg = sgr_has_param(open, "48");
    let has_bold = sgr_has_param(open, "1");
    let has_italic = sgr_has_param(open, "3");
    if has_bg {
        if has_bold && has_italic {
            return "\x1b[39m\x1b[49m\x1b[22m\x1b[23m";
        }
        if has_bold {
            return "\x1b[39m\x1b[49m\x1b[22m";
        }
        if has_italic {
            return "\x1b[39m\x1b[49m\x1b[23m";
        }
        return "\x1b[39m\x1b[49m";
    }
    if has_bold && has_italic {
        return "\x1b[39m\x1b[22m\x1b[23m";
    }
    if has_bold {
        return "\x1b[39m\x1b[22m";
    }
    if has_italic {
        return "\x1b[39m\x1b[23m";
    }
    "\x1b[39m"
}
