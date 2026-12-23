//! Which of two palettes the band paints in, decided once at start-up.
//!
//! A band drawn at the bottom of the terminal's *normal* buffer shares the
//! screen with the user's shell, so its rows have to read against a background
//! this process did not choose and cannot see. Three things can say what that
//! background is, and they are consulted in the order of how much each one
//! knows (`theme_detection.zig:22-37`):
//!
//! 1. [`ENV`] -- the user said so. Exactly `light` or `dark`, case-insensitively
//!    (`theme_detection.zig:15-20`); anything else is not an answer and is
//!    ignored rather than guessed at.
//! 2. The terminal's own answer to an `OSC 11` background query ([`QUERY`]),
//!    read back off standard input before [`super::probe::DEADLINE`].
//! 3. `COLORFGBG`, which some terminals export and most do not.
//!
//! and when none of them says anything, **dark** -- the assumption the terminal
//! world defaults to, and the one upstream falls back on
//! (`theme_detection.zig:36`).
//!
//! The query is not asked at all when [`ENV`] already decided, because a
//! terminal that will not answer costs the deadline and there is nothing left
//! for the answer to change. When it *is* asked it shares one read with the
//! launch's cursor report ([`super::probe`]) rather than opening a second one:
//! see [`QUERY`] for why that is exact rather than merely cheaper.
//!
//! The palette a session **starts** in is decided that way, and it does not
//! stay decided: a terminal whose user switches their system theme mid-session
//! says so, and this module carries that half of the protocol too -- mode 2031
//! asks to be told ([`super::term::MODE_SET`]), [`MODE_QUERY`] asks outright,
//! and [`notification`] reads the answer either arrives as. What is *not* here
//! is upstream's live RGB monitor (`theme_monitor.zig`): a notification carries
//! a [`Mode`] and nothing else, so a session following one is following which
//! way round the terminal is rather than re-reading its background colour.

use std::ffi::OsStr;
use std::sync::OnceLock;

use super::check::Color;

/// Whether this process draws colours, once a launch has decided it.
static COLOURS: OnceLock<bool> = OnceLock::new();

/// Whether colours are on: the one place that says so.
///
/// Off, a session keeps everything else it draws -- bold, italic, underline,
/// strike, reverse and links -- as fx v0.0.21's does (`colors_enabled`,
/// `src/core/terminal/engine.zig:3804-3809`). What asks is what writes: the
/// row every painter goes through ([`super::frame::row_text`]) and the line
/// that names the session to resume. A palette goes on answering with its
/// colours either way, so a painter never has to ask; a new writer outside a
/// row -- a terminal colour set with `OSC 10` or `11` -- does.
///
/// For the whole process, as fx's is, because the painter, the grid and the
/// output check read a row apart and have to read it alike.
pub(crate) fn colours_on() -> bool {
    COLOURS.get().copied().unwrap_or(true)
}

/// Decides [`colours_on`] from the value of `NO_COLOR`, before anything is
/// painted. The first call decides; a session never changes its mind.
pub(crate) fn decide_colours(no_color: Option<&OsStr>) {
    let _ = COLOURS.set(wants_colours(no_color));
}

/// `NO_COLOR` set to anything but nothing turns colours off, `0` too
/// (`noColorValue`, `terminal_env.zig:11-13@v0.0.21`; no-color.org).
fn wants_colours(no_color: Option<&OsStr>) -> bool {
    no_color.is_none_or(OsStr::is_empty)
}

/// The variable that fixes the palette without asking the terminal.
///
/// Upstream's `FX_THEME` (`theme_detection.zig:16`), under xfx's own prefix.
pub(crate) const ENV: &str = "XFX_THEME";

/// The background colour query (`OSC 11 ; ? ST`), as upstream spells it
/// (`terminal.zig:9`).
///
/// **Written immediately before the launch's `CSI 6n`, and that ordering is the
/// whole of why a terminal which does not implement this one costs nothing.**
/// A terminal answers the queries in its input stream in the order it parsed
/// them, so the cursor report is a *fence*: when it arrives without a
/// background reply in front of it, the background reply is not late, it is
/// never coming, and the read can stop. Upstream does the same thing with a
/// primary device attributes request instead
/// (`terminal.zig:10-11 theme_background_query_with_fence`,
/// `theme_monitor.zig:181-183`); here the cursor report is already being asked
/// for and already being waited on, so it is the fence and no third query is
/// written.
///
/// The cost is therefore paid only by a terminal that answers *neither*, which
/// waits [`super::probe::DEADLINE`] once -- not once per query.
pub(crate) const QUERY: &str = "\u{1b}]11;?\u{1b}\\";

/// What every answer to [`QUERY`] begins with, and nothing else does.
///
/// The `OSC` number **is** the reply's identity: `11` is the question this
/// module asked, and a string that opens with anything else -- a `0` retitling
/// the window, a `10` reporting the foreground -- is a different conversation
/// that happens to share the stream. [`super::probe`] uses this to tell the two
/// apart, because the one it consumes it must consume and the other it must
/// give back untouched.
///
/// Deliberately the envelope and not the body: a terminal that answers `11`
/// with something [`parse_osc11`] cannot read has still *answered*, and the
/// bytes of a malformed answer are not keystrokes. They are consumed, the parse
/// returns `None`, and [`detect`] asks `COLORFGBG` next.
pub(crate) const REPLY_PREFIX: &str = "\u{1b}]11;";

/// Whether a complete `OSC` string is an answer to [`QUERY`].
pub(crate) fn is_background_reply(text: &str) -> bool {
    text.starts_with(REPLY_PREFIX)
}

/// The question a running session asks: *which way round are you now?*
///
/// `DSR ? 996 n`, upstream's `theme_monitor.zig:288-289` pair with mode 2031:
/// the mode asks the terminal to volunteer a [`notification`] when its
/// background changes, and this asks for one outright. A session needs both
/// because the mode only covers changes that happen while somebody is listening
/// -- a process that was stopped, handed the terminal back, and resumed was not.
///
/// **Not written at launch by anything but [`super::probe`]**, and not written
/// at all by a session whose palette [`ENV`] already decided: a terminal that
/// does not implement 2031 answers neither this nor [`QUERY`], and a decided
/// session has nothing for either answer to change.
pub(crate) const MODE_QUERY: &str = "\u{1b}[?996n";

/// What a `CSI ? 997 ; N n` says the terminal's background just became
/// (`theme_monitor.zig:288-289`).
///
/// `params` is the sequence's parameter bytes **with its private-marker
/// prefix**, exactly as the decoder framed them, and the match is on those
/// bytes rather than on numbers they parse to. That is the same strictness
/// [`super::input`] gives the paste markers and for the same reason: `?0997;1`
/// and `?997;1;0` parse to the same pair and are not sequences any terminal
/// sends, so reading them as a theme change would be inventing a report out of
/// a stream that carried none. `None` is every one of those, and the caller
/// answers it the way it answers any sequence it has no binding for.
///
/// Two values and no third: `1` is dark and `2` is light. A `?997;3` is a
/// terminal saying something this protocol has no meaning for, and guessing at
/// it would repaint the band on a report nobody made.
pub(crate) fn notification(params: &[u8]) -> Option<Mode> {
    match params {
        b"?997;1" => Some(Mode::Dark),
        b"?997;2" => Some(Mode::Light),
        _ => None,
    }
}

/// Which way round the terminal's colours are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Dark,
    Light,
}

/// The colours the band paints its own rows in.
///
/// Four of the roles are the band's, because four of its rows carry colour in
/// this phase: the rule that separates the document from the band, the hint row
/// at the bottom, a refusal shown on it, and the activity row a running turn
/// adds above the rule. The composer's own rows carry none, which is upstream's
/// choice too -- `input_bar_style` is empty in both themes
/// (`render.zig:69,88`). The fifth is the **document's**: the answer text a
/// transcript row is made of (`BODY`).
///
/// Every accessor answers with a whole SGR sequence rather than with a colour
/// number, so a painter concatenates and never formats, and
/// [`reset`](Self::reset) is the only way a run ends.
///
/// **One notation at every depth: `38;5;N`.** Upstream's builtins are
/// 256-colour literals whatever the terminal claims (`fx_dark`, `fx_light`,
/// `src/core/shared/theme.zig:75-159@481104fd`), copied verbatim into the
/// renderer (`applyTheme`, `src/ui/render.zig:69-90`); its truecolor claim
/// reaches a selected theme's diff markers and the Ultra mark alone
/// (`render.zig:92-104,395`), and its capture under `COLORTERM=truecolor` is
/// byte-identical to its 256-colour one
/// (`.prd/tui-phase5/receipts/inline-code-truecolor/fx-tc-vs-256.txt`). So a
/// palette is a mode and nothing else: there is no depth for it to be painted
/// at, and the Ultra mark reads the terminal's claim by upstream's own rule
/// ([`ultra_marker`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Palette {
    pub(crate) mode: Mode,
}

/// What ends every run of colour this crate writes.
///
/// `CSI 0 m` rather than `CSI m`: the two mean the same thing to a terminal,
/// and the explicit parameter is the one a reader of the byte stream can be
/// sure about.
const RESET: &str = "\u{1b}[0m";

/// What marks something the user stopped, wherever fx v0.0.16 writes it: a
/// cancelled turn's line and a cancelled tool call's own line
/// (`lifecycleMarker(.cancelled)`, `vercel-labs/fx@481104fd
/// src/ui/transcript/runtime.zig:618`, in the [`Palette::warning`] grey), and a
/// question batch the user refused (`writeCancelledResolution`,
/// `src/ui/footer/question_ui.zig:513-519`, in [`Palette::notice_label`]'s).
/// U+25AA since c29d5bfc; c1db919 wrote U+25A0, the same colours.
///
/// Only ever written: xfx keeps no rendered row it reads back. A saved
/// session records how a call or a turn ended, not its line
/// (`crate::session::ToolEnding`, `crate::session::TerminalReason`), and a
/// resume draws the line again from that, so an older session replays with
/// this mark too -- where fx, which replays a session's own rows, still
/// reads U+25A0 (`tool_group_projection.zig:323-324`,
/// `src/ui/footer/render_input.zig:732-733`).
pub(crate) const CANCELLED_MARK: &str = "\u{25aa}";

/// The greys upstream paints these four roles in, by 256-colour index
/// (`render.zig:28,29,34` dark and `render.zig:70,71,76` light, for the
/// first three).
///
/// The third is upstream's `system_notice_text_style`, which is what a refusal
/// on the hint row is: xfx's own words about something that did not happen.
///
/// The fourth is the activity row's. Upstream paints its thinking marker and
/// the label/elapsed beside it in `permission_auto_style`
/// (`shimmer_runtime.zig:262-291`), whose dark/light greys are
/// `render.zig:55,86,105`'s `252`/`238` -- pinned here exactly, because that
/// is the only fact upstream settles about this row's colour. What is *not*
/// borrowed is the name: a running turn and a granted permission happen to
/// share upstream's grey, not upstream's meaning, so this crate calls the
/// role what it is -- an ongoing, neutral turn status -- and never
/// `permission_auto`.
/// The fifth is the answer text itself, which upstream paints in the same grey
/// as the hint row (`render.zig:29` dark and `:71` light -- `255` and `235`).
/// Spelled as a role of its own rather than read off [`HINT`], because the two
/// are the same colour and not the same decision: a phase that retints the hint
/// row must not silently retint every row of the document with it.
///
/// The sixth and seventh are upstream's `statusline_style` and `dim_style`
/// (`core/shared/theme.zig`, `c1db919`): the grey the hint row's text is
/// written in, with the permission mode lifted out of it in the activity
/// row's grey (`permission_auto_style`), and the grey the welcome line's
/// version and the transcript's turn summary are written in.
///
/// The eighth is a **notice's label** when the notice reports an outcome: the
/// glyph and topic of a success, a warning or an error. Upstream paints those
/// three in `green_style`, `warning_style` and `red_style`
/// (`app_render_runtime.zig:531-533`), which are the same grey in each theme
/// (`theme.zig:86-88` dark, `:129-131` light) -- `✗ command:` in 252 over a
/// body in the notice grey, as `fx-basic-40x120-version-trailing-space.ansi`
/// shows. The same number as [`ACTIVITY`] and not the same decision, for the
/// reason [`BODY`] is not [`HINT`]: the activity row is the band's, and this
/// one is written into the document, where a theme report has to find it.
///
/// The ninth is upstream's `diff_added_style` / `diff_removed_style`, which a
/// permission question's review paints the changed lines and the `+N  -N`
/// counts in. Both are the same grey in either theme: the diff is monochrome
/// until a theme is explicitly pinned (`render.zig:93-105`), and xfx pins
/// none. Band and review-plane rows only -- never the document -- so a theme
/// report has nothing of it to retint ([`Palette::document_retint`]).
///
/// The tenth is upstream's `warning_style` (`core/shared/theme.zig:86,129`,
/// `c1db919`) in the tool group: the `▪` a cancelled tool call is marked with
/// in the transcript. The same grey as the eighth in both modes, and a role
/// of its own for the reason the fifth is one -- the two are the same colour
/// and not the same decision.
///
/// The eleventh is upstream's `tool_stdout_style` (`theme.zig:103` dark, `:147`
/// light): what a cancelled call's own line names it by, after `▪ Cancelled`.
/// The **same grey in both themes** -- 245 -- which is why it is a role and not
/// the statusline's: on a light screen the two part ways (241 and 245).
///
/// The twelfth is the shell highlighter's word grey -- a command's words in a
/// tool group's row, keywords, functions, variables and operators
/// (`markdown::theme` `FX_DARK`/`FX_LIGHT` syntax, `252`/`238`). The
/// highlighter paints them, not this table; the role is here so a theme report
/// can find them ([`Self::document_retint_in`]).
///
/// The thirteenth is the answer under an answered question in the
/// document's summary of a question batch, which upstream writes in
/// `statusline_style` (`writeQuestionAnswerResolution`, `question_ui.zig:481`)
/// -- the [`STATUSLINE`] numbers under a name of their own, for the reason
/// [`BODY`] is not [`HINT`]: the hint row is the band's, and this row is the
/// document's, where a theme report has to find it. Two of the document's
/// roles share a number with it in one mode each ([`DIM`]'s `245` in the dark,
/// [`NOTICE`]'s `241` in the light), so a report finds it by the row it is on,
/// which is recorded as one ([`DocumentRow::Answer`]).
///
/// The fourteenth is upstream's `red_style` **on the hint row**: the one-time
/// full-access warning flush with its last column
/// (`input_presentation.zig:565`, `cap/fx-permissions-40x120-full.ansi`). The
/// same grey as [`LABEL`] in each theme (`theme.zig:86-88`, `:129-131`) and not
/// the same decision: that one is written into the document, and this one is
/// the band's alone, so a theme report has nothing of it to retint.
///
/// The fifteenth is the foreground of the `@` file picker's marked row,
/// upstream's `approval_button_inactive_style` (`theme.zig:96` dark, `:139`
/// light): the hint grey over a background of its own ([`Palette::selected`]).
/// Band rows only, so nothing of it is in the document for a theme report to
/// find.
///
/// The sixteenth is the highlighter's comment grey in an answer's code block
/// (`markdown::theme` `FX_DARK`/`FX_LIGHT` `comment_style`, `theme.zig:111`
/// dark and `:154` light, `481104fd`): `245` and `243`. The highlighter
/// paints it, not this table; the role is here so a theme report can find it
/// on a row recorded as a code block's ([`DocumentRow::Code`]). It shares the
/// dark number with [`DIM`] and the light one with nothing, and upstream does
/// not move it as it moves a summary's `245`: a theme switch draws the block
/// again in the new theme's palette (`transcript_blocks.zig:2023-2029`), so
/// the comment goes to `243`, not to the summary's `247`.
const DARK: [u8; 16] = [
    240, 255, 250, 252, 255, 245, 245, 252, 252, 252, 245, 252, 245, 252, 255, 245,
];
const LIGHT: [u8; 16] = [
    250, 235, 241, 238, 235, 241, 247, 238, 238, 238, 245, 238, 241, 238, 237, 243,
];

/// Where in one of those tuples each role sits.
const DIVIDER: usize = 0;
const HINT: usize = 1;
const NOTICE: usize = 2;
const ACTIVITY: usize = 3;
const BODY: usize = 4;
const STATUSLINE: usize = 5;
const DIM: usize = 6;
const LABEL: usize = 7;
const DIFF: usize = 8;
const WARNING: usize = 9;
const TOOL: usize = 10;
const COMMAND: usize = 11;
const ANSWER: usize = 12;
const DANGER: usize = 13;
const SELECTED: usize = 14;
const COMMENT: usize = 15;

/// What kind of document row a theme report is repainting, **recorded with
/// the row when it was written** (`super::transcript::Append::kinds`, kept per
/// line by `super::grid::Grid`).
///
/// A report recognises a cell by the colour it holds, and three of xfx's
/// document colours are **one grey on a dark screen and two on a light one**:
/// the statusline grey a tool group's rows and an answered question's answer
/// are written in, and the dim grey of a turn's summary, are all 245 on dark,
/// and 241, 241 and 247 on light. A cell cannot say which it is, and neither
/// can the cell a row opens with -- an answer row opens with the same painted
/// blank a summary does. The writer can, so the row carries it, and the cell's
/// colour is answered within it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum DocumentRow {
    /// Every row that is none of the below.
    #[default]
    Plain,
    /// A tool group's header (`●`) or one of its call rows (`├`, `└`), which
    /// a theme report draws again from its writer's drawings of it
    /// ([`Redraw`]) and never recolours by colour
    /// ([`Palette::document_retint_in`]).
    ToolGroup,
    /// A cancelled call's own line under its group (`▪`).
    ToolStopped,
    /// The answer under an answered question, in the document's record of a
    /// question batch ([`ANSWER`]).
    Answer,
    /// A row of a code block in an answer: its frame and its highlighted
    /// lines ([`COMMENT`], [`COMMAND`], [`NOTICE`]).
    Code,
    /// A row of a table in an answer, which a theme report leaves as it was
    /// drawn: upstream keeps a table out of the switch's rewrite
    /// (`store.zig:3758@481104fd`) and draws it again from cells styled when
    /// the table was added (`block_render.zig:458`; `renderTableForTranscript`
    /// takes no theme, `transcript_blocks.zig:980-984`), so a table's inline
    /// code and links keep the shade they were drawn in.
    Table,
}

/// A document row **as its writer draws it in each mode**, recorded with the
/// row ([`super::transcript::Append::redraws`], kept per line by
/// `super::grid::Grid`): what a theme report puts back on the row in place of
/// recolouring what it holds.
///
/// A tool group's row is the one so recorded (`super::toolgroup`), because
/// upstream does not recolour it: it projects the group again in the theme
/// then in force (`tool_group_projection.zig:558-640,742-784@481104fd`). Two
/// finished drawings rather than the group they came from, so the grid that
/// keeps them knows nothing of tool calls and the drawing a report puts back
/// is the writer's own, byte for byte.
///
/// Shared, not copied: a row is handed from the group to the transcript, the
/// append and the grid's two copies of the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Redraw {
    drawn: std::sync::Arc<[String; 2]>,
    /// What the row is once the rows under it are collapsed away, for a
    /// group's header, which then counts what they said.
    folded: Option<std::sync::Arc<[String; 2]>>,
}

impl Redraw {
    /// The row drawn in the dark palette and in the light one.
    pub(crate) fn new(dark: String, light: String) -> Self {
        Self {
            drawn: std::sync::Arc::new([dark, light]),
            folded: None,
        }
    }

    /// The same row, which is `folded` once the rows under it go.
    pub(crate) fn folding_to(self, folded: Self) -> Self {
        Self {
            folded: Some(folded.drawn),
            ..self
        }
    }

    /// The row once the rows under it have gone, where that is another.
    pub(crate) fn folded(&self) -> Option<Self> {
        self.folded.as_ref().map(|drawn| Self {
            drawn: std::sync::Arc::clone(drawn),
            folded: None,
        })
    }

    /// The row as it is drawn in `mode`.
    pub(crate) fn drawn(&self, mode: Mode) -> &str {
        match mode {
            Mode::Dark => &self.drawn[0],
            Mode::Light => &self.drawn[1],
        }
    }

    /// Both drawings, each changed by `cut` -- cut to the width the row is
    /// written at (`super::transcript`'s `ellipsized`).
    pub(crate) fn map(&self, mut cut: impl FnMut(&str) -> String) -> Self {
        let mut both = |drawn: &[String; 2]| std::sync::Arc::new([cut(&drawn[0]), cut(&drawn[1])]);
        Self {
            drawn: both(&self.drawn),
            folded: self.folded.as_deref().map(both),
        }
    }
}

impl Palette {
    /// The rule between the document and the band.
    pub(crate) fn divider(&self) -> &'static str {
        self.paint(DIVIDER)
    }

    /// The band's last row.
    pub(crate) fn hint(&self) -> &'static str {
        self.paint(HINT)
    }

    /// A refusal shown on that row.
    pub(crate) fn notice(&self) -> &'static str {
        self.paint(NOTICE)
    }

    /// The row a running turn adds above the rule.
    ///
    /// A neutral, ongoing-turn status -- what is running, or that a decision
    /// on it is pending -- and nothing more: not a success, an error, a
    /// permission grant or a progress percentage. See [`DARK`]/[`LIGHT`] for
    /// why this shares upstream's colour without sharing upstream's name for
    /// it.
    pub(crate) fn activity(&self) -> &'static str {
        self.paint(ACTIVITY)
    }

    /// The hint row's own text (`statusline_style`).
    pub(crate) fn statusline(&self) -> &'static str {
        self.paint(STATUSLINE)
    }

    /// The mark of a call that did what it was asked, in the full transcript
    /// (`system_notice_text_style`).
    pub(crate) fn succeeded(&self) -> &'static str {
        self.paint(NOTICE)
    }

    /// Secondary text: the welcome line's version, a turn's summary.
    pub(crate) fn dim(&self) -> &'static str {
        self.paint(DIM)
    }

    /// What marks something the user stopped: a cancelled tool call's `▪`.
    pub(crate) fn warning(&self) -> &'static str {
        self.paint(WARNING)
    }

    /// What a cancelled call's own line names it by ([`TOOL`]): 245 on either
    /// screen.
    pub(crate) fn tool_output(&self) -> &'static str {
        self.paint(TOOL)
    }

    /// A notice's glyph and topic when it reports an outcome -- a success, a
    /// warning, an error ([`LABEL`]).
    pub(crate) fn notice_label(&self) -> &'static str {
        self.paint(LABEL)
    }

    /// The mark and the topic of a notice that reports no outcome: the colour
    /// of upstream's label slot (`system_notice_label_style`,
    /// `theme.zig:127,171@1790ba8e6`: 255 dark, 235 light), which is the answer
    /// text's own, so a theme report finds both in one place
    /// ([`Self::document_retint`]).
    pub(crate) fn notice_topic(&self) -> &'static str {
        self.paint(BODY)
    }

    /// The label of a row in an information panel: the label grey, bold
    /// (`system_notice_label_style`, `theme.zig:83` dark and `:126` light,
    /// `c1db919`; `info_panel_presentation.zig:121`).
    ///
    /// Spelled per pair like [`Self::subtitle`], because a bold run is not one
    /// of the table's sequences. The colour is [`LABEL`]'s, which is what lets
    /// a theme report repaint it: the retint replaces the foreground and
    /// leaves the bold where it is (`super::grid`'s `retint_document`).
    pub(crate) fn notice_heading(&self) -> &'static str {
        match self.mode {
            Mode::Dark => "\u{1b}[1;38;5;252m",
            Mode::Light => "\u{1b}[1;38;5;238m",
        }
    }

    /// A changed line of a permission question's review, and the counts that
    /// sum it up (`diff_added_style`, `diff_removed_style`).
    pub(crate) fn diff(&self) -> &'static str {
        self.paint(DIFF)
    }

    /// The answer under an answered question, in the document's summary of a
    /// question batch (`statusline_style`, `question_ui.zig:481`; [`ANSWER`]).
    pub(crate) fn answer(&self) -> &'static str {
        self.paint(ANSWER)
    }

    /// The hint row's warning that every permission check is off ([`DANGER`]).
    pub(crate) fn danger(&self) -> &'static str {
        self.paint(DANGER)
    }

    /// What a permission question emphasises: the marked choice and the
    /// command it would run (`tag_style`). Upstream's `tag_style` and
    /// `subtitle_style` are one sequence in both themes, so this is
    /// [`Self::subtitle`]'s by value and a role of its own by meaning.
    pub(crate) fn strong(&self) -> &'static str {
        self.subtitle()
    }

    /// Reverse video and nothing else: the one-cell caret upstream paints in a
    /// draft it owns (`question_ui.zig:323-399`, `approval_ui.zig:1662`), and a
    /// selection in the composer (`appendLayoutUnit`,
    /// `input_presentation.zig:995-1021`, which writes `ESC[7m` before a
    /// selected unit and the reset after it). The same in every mode, because
    /// it names no colour -- it swaps the two the terminal already has.
    pub(crate) fn reverse(&self) -> &'static str {
        "\u{1b}[7m"
    }

    /// Bold and nothing else: a question's title and the path it is about
    /// (`bold_style`). The same in every mode, because it names no colour.
    pub(crate) fn bold(&self) -> &'static str {
        "\u{1b}[1m"
    }

    /// The `@` file picker's marked row: a grey bar behind the hint grey
    /// (`approval_button_inactive_style`, `theme.zig:96` dark and `:139` light;
    /// `composeFilePickerOptionRow`, `picker_presentation.zig:827-849`).
    ///
    /// The background first and the foreground after it, in upstream's order.
    /// The background is spelled per pair here rather than put in the table,
    /// because the table is foregrounds and this is the one background the
    /// band paints; the foreground is the table's [`SELECTED`]. What ends it is
    /// [`Self::reset`], which closes the background with everything else -- and
    /// `super::grid` closes every attribute before an `EL`, so the bar never
    /// bleeds into the rest of the row.
    pub(crate) fn selected(&self) -> String {
        let background = match self.mode {
            Mode::Dark => "\u{1b}[48;5;239m",
            Mode::Light => "\u{1b}[48;5;251m",
        };
        format!("{background}{}", self.paint(SELECTED))
    }

    /// The welcome line's brand: the hint grey, bold (`subtitle_style`).
    pub(crate) fn subtitle(&self) -> &'static str {
        match self.mode {
            Mode::Dark => "\u{1b}[1;38;5;255m",
            Mode::Light => "\u{1b}[1;38;5;235m",
        }
    }

    /// What ends a run, in either mode.
    pub(crate) fn reset(&self) -> &'static str {
        RESET
    }

    /// What this palette repaints an **already painted** document cell in, or
    /// `None` for a cell it has nothing to say about.
    ///
    /// Five of the roles reach a plain document row -- the answer text
    /// (`BODY`), xfx's own lines ([`Self::notice`]), the quiet rows (`DIM`), an
    /// outcome notice's label ([`Self::notice_label`]) and a cancelled tool
    /// call's mark ([`Self::warning`]) -- and a cell is recognised by the
    /// colour it is *holding*, in **either** mode. Both sides map onto the mode
    /// in force rather than old-to-new, and that is what makes a run of reports
    /// converge: a chained pair would take a session reported dark, light and
    /// dark again back to light, because the second report would find cells
    /// the first one never reached.
    ///
    /// `None` is most of a screen, and each of its three shapes is a decision.
    /// A colour this crate did not paint is somebody else's -- the user's own
    /// echo carries none at all -- and is left exactly as it is. A cell already
    /// in this palette's grey is not a cell to rewrite, which is what makes a
    /// report that flipped and flipped back cost no bytes. And a direct
    /// (`38;2`) spelling is not this crate's painting: it spells every grey
    /// `38;5`, as upstream's builtins are at every depth ([`Palette`]), so
    /// whatever spelt one there is somebody else.
    pub(crate) fn document_retint(&self, colour: Color) -> Option<&'static str> {
        // xfx's own colours in the document: its notices, the card's rail
        // (`HINT`, the same grey `BODY` names), the quiet rows -- the
        // welcome line's version, a turn's summary and a cancelled notice's
        // label (`DIM`) -- the label of a notice that reports an outcome
        // (`LABEL`), bold or not, and a cancelled tool call's `▪` (`WARNING`),
        // the same grey under another name. An answered question's answer is
        // not here: it is only ever on a row recorded as one
        // ([`DocumentRow::Answer`]), where it is answered alone.
        let role = [NOTICE, BODY, DIM, LABEL, WARNING]
            .into_iter()
            .find(|&role| {
                [Mode::Dark, Mode::Light]
                    .into_iter()
                    .any(|mode| Self::shade(role, mode) == colour)
            })?;
        if Self::shade(role, self.mode) == colour {
            return None;
        }
        Some(self.paint(role))
    }

    /// [`Self::document_retint`], for a cell on a row of the kind given.
    ///
    /// **A tool group's rows answer nothing** ([`DocumentRow::ToolGroup`]):
    /// upstream does not recolour them, it projects the group again in the
    /// theme then in force (`formatGroupBlock`,
    /// `tool_group_projection.zig:558-640@481104fd`; the command through
    /// `highlightCommandPhrase` with `shared_theme.current()`, `:742-784`), so
    /// a theme report draws each of them again from what its writer recorded
    /// with it ([`Redraw`], `super::grid::Grid::retint_document`). A
    /// recolouring by colour could not: at 256 colours a string's light 241
    /// and a comment's dark 245 are the statusline's own greys in that mode,
    /// and no rule over a cell's colour tells them apart
    /// (`p5-toolgroup-retint`, `-light`).
    ///
    /// **A cancelled call's own line is not projected again.** Upstream draws
    /// that entry's own bytes (`tool_group_projection.zig:649-664@481104fd`),
    /// which a switch rewrites through the builtin token table
    /// (`store.zig:3745-3750,3784-3800`) whatever the terminal claims:
    /// 255/235, 252/238, 250/241 and 245/247. So the line is answered by those four pairs
    /// ([`HINT`], [`WARNING`] -- the words' grey too --, [`NOTICE`], [`DIM`]):
    /// its argument, drawn in [`TOOL`]'s 245 on either screen, goes to 247 on a
    /// light one, a comment drawn dark with it, and a comment drawn light
    /// (243, in no pair) stays (`p5-toolstop-retint`, `-light`, `-tc`,
    /// `-light-tc`).
    ///
    /// A code block's rows are the highlighter's greys and nothing else: its
    /// words ([`COMMAND`]), its strings and numbers (the notice grey they
    /// share on dark) and its comments ([`COMMENT`]) -- so on those rows a
    /// dark `245` is a comment and goes to `243`, which is the colour upstream
    /// draws the block in again after a switch, and a light `243` comes back.
    ///
    /// A table's rows answer nothing ([`DocumentRow::Table`]), and neither do
    /// a tool group's (above).
    pub(crate) fn document_retint_in(
        &self,
        row: DocumentRow,
        colour: Color,
    ) -> Option<&'static str> {
        let roles: &[usize] = match row {
            DocumentRow::Plain => return self.document_retint(colour),
            // Drawn again, never recoloured.
            DocumentRow::ToolGroup => return None,
            // Upstream's token table, at every depth: its four pairs.
            DocumentRow::ToolStopped => &[WARNING, HINT, NOTICE, DIM],
            DocumentRow::Answer => &[ANSWER],
            DocumentRow::Code => &[COMMENT, COMMAND, NOTICE],
            DocumentRow::Table => return None,
        };
        let role = roles.iter().copied().find(|&role| {
            [Mode::Dark, Mode::Light]
                .into_iter()
                .any(|mode| Self::shade(role, mode) == colour)
        })?;
        if Self::shade(role, self.mode) == colour {
            return None;
        }
        Some(self.paint(role))
    }

    /// One role's colour in `mode`, **as a value**.
    ///
    /// The comparison side of [`Self::document_retint`], and it does not go
    /// through [`Self::paint`] on purpose: what a cell holds was decoded from
    /// the wire into a [`Color`], so a match made on the bytes this module
    /// happens to spell a colour with would be comparing a sequence with
    /// itself. Always an index: a direct grey is no colour this palette
    /// paints ([`Palette`]).
    fn shade(role: usize, mode: Mode) -> Color {
        Color::Indexed(match mode {
            Mode::Dark => DARK[role],
            Mode::Light => LIGHT[role],
        })
    }

    /// One role's sequence.
    ///
    /// A table rather than a `match` per accessor, because the thing that must
    /// be true of this module is that the two modes have the *same shape* and
    /// differ only in the number -- and a table is that claim written down.
    fn paint(&self, role: usize) -> &'static str {
        let index = match self.mode {
            Mode::Dark => DARK[role],
            Mode::Light => LIGHT[role],
        };
        ansi256(index)
    }
}

/// The 256-colour foreground sequence for one index.
///
/// Spelled out per index rather than formatted, because these are `&'static
/// str`: a painter concatenates them into a row and nothing allocates to paint
/// a frame. The set is closed on purpose -- it is exactly [`DARK`] and
/// [`LIGHT`], and the render allowlist ([`super::pacer::colour_at`]) is written
/// to the same closed shape.
fn ansi256(index: u8) -> &'static str {
    match index {
        235 => "\u{1b}[38;5;235m",
        237 => "\u{1b}[38;5;237m",
        238 => "\u{1b}[38;5;238m",
        240 => "\u{1b}[38;5;240m",
        241 => "\u{1b}[38;5;241m",
        243 => "\u{1b}[38;5;243m",
        245 => "\u{1b}[38;5;245m",
        247 => "\u{1b}[38;5;247m",
        250 => "\u{1b}[38;5;250m",
        252 => "\u{1b}[38;5;252m",
        255 => "\u{1b}[38;5;255m",
        // Unreachable from `paint`, whose only inputs are the two tables above.
        // A grey a future palette adds and forgets to spell here reads as no
        // colour at all rather than as a wrong one.
        _ => "",
    }
}

/// What a whole `OSC 11` reply says the background is, when it is one
/// (`theme_protocol.zig:11-40`).
///
/// The reply carries the background as three hexadecimal components of one to
/// four digits each, and the mode is the perceived luminance of them:
/// `(299 r + 587 g + 114 b) / 1000` over half of `0xffff` is light. The
/// weights are the ITU-R BT.601 luma coefficients, which is what upstream uses
/// and what makes a saturated blue read as dark while a yellow of the same
/// arithmetic mean reads as light.
///
/// Anything that is not exactly this shape is `None` -- not a guess, and not a
/// dark. The caller's next question is `COLORFGBG`, and "the terminal did not
/// answer" has to be tellable from "the terminal said dark" for that question
/// to be asked at all.
pub(crate) fn parse_osc11(reply: &str) -> Option<Mode> {
    let body = reply.strip_prefix("\u{1b}]11;rgb:")?;
    let body = body
        .strip_suffix("\u{1b}\\")
        .or_else(|| body.strip_suffix('\u{07}'))?;
    let mut components = body.split('/');
    let mut channel = || component(components.next());
    let (red, green, blue) = (channel()?, channel()?, channel()?);
    if components.next().is_some() {
        return None;
    }
    // Each channel is at most `0xffff`, so the weighted sum is at most
    // `0xffff * 1000` and stays inside a `u32` without a widening step.
    let luminance = (red * 299 + green * 587 + blue * 114) / 1000;
    Some(if luminance > 32768 {
        Mode::Light
    } else {
        Mode::Dark
    })
}

/// One hexadecimal component of an `OSC 11` reply, scaled to sixteen bits
/// (`theme_protocol.zig:78-84`).
///
/// A terminal may answer in one, two, three or four digits per channel, and
/// `f`, `ff`, `fff` and `ffff` all mean *full*. Scaling by the width's own
/// maximum rather than by shifting is what makes that true: `f` becomes
/// `0xffff` and not `0x000f`.
fn component(part: Option<&str>) -> Option<u32> {
    let part = part?;
    if part.is_empty() || part.len() > 4 {
        return None;
    }
    let value = u32::from_str_radix(part, 16).ok()?;
    // `part.len()` is 1..=4, so the shift is 4..=16 and the maximum is at least
    // 15 -- never zero, so the division below is safe.
    let maximum = (1u32 << (part.len() * 4)) - 1;
    Some(value * 0xffff / maximum)
}

/// What `COLORFGBG` says the background is, when it says anything
/// (`theme_protocol.zig:68-76`).
///
/// The value is a **semicolon**-separated list whose last field is the
/// background index -- `rxvt` writes `fg;bg` and some terminals write
/// `fg;cursor;bg` -- and an index of 8 or more is one of the bright half of the
/// sixteen, which is a light background.
///
/// Semicolons only, because that is the whole of the separator upstream reads
/// (`theme_protocol.zig:69-73` scans for `;` and for nothing else) and there is
/// no terminal on record writing this variable any other way. A colon form
/// would be a shape invented here rather than parsed from anything real.
///
/// `None` rather than upstream's `false` for a value that is not a list of
/// numbers, because this answers a question in a chain: a garbled `COLORFGBG`
/// must not be reported as the terminal having said *dark*.
pub(crate) fn from_colorfgbg(value: &str) -> Option<Mode> {
    let (_, background) = value.rsplit_once(';')?;
    let background: u8 = background.parse().ok()?;
    Some(if background >= 8 {
        Mode::Light
    } else {
        Mode::Dark
    })
}

/// What [`ENV`] says, when it says one of the two things it may say
/// (`theme_detection.zig:15-20`).
///
/// Case-insensitive, and `None` for everything else. A variable set to
/// `Light`, `DARK` or `1` is three different situations and only the first two
/// are answers; the third is a user who meant something this program does not
/// implement, and guessing at it would be worse than asking the terminal.
fn from_env(value: &str) -> Option<Mode> {
    if value.eq_ignore_ascii_case("light") {
        Some(Mode::Light)
    } else if value.eq_ignore_ascii_case("dark") {
        Some(Mode::Dark)
    } else {
        None
    }
}

/// Whether the palette is already decided without asking the terminal.
///
/// The launch consults this *before* it writes anything, because the query it
/// would otherwise write is the one thing here that costs time.
pub(crate) fn decided(env_theme: Option<&str>) -> bool {
    env_theme.and_then(from_env).is_some()
}

/// The mode, from every source in the order they outrank each other
/// (`theme_detection.zig:22-37`).
pub(crate) fn detect(env_theme: Option<&str>, osc: Option<Mode>, colorfgbg: Option<&str>) -> Mode {
    env_theme
        .and_then(from_env)
        .or(osc)
        .or_else(|| colorfgbg.and_then(from_colorfgbg))
        .unwrap_or(Mode::Dark)
}

/// The mode the terminal **said** it is in, by its answer or by its
/// environment: [`detect`] without the user's pin and without the dark that is
/// only assumed (`Detection.known`, `theme_detection.zig:16-19,33-52@v0.0.21`).
///
/// What a command may be told ([`crate::process::terminal_background`]).
pub(crate) fn measured(
    env_theme: Option<&str>,
    osc: Option<Mode>,
    colorfgbg: Option<&str>,
) -> Option<Mode> {
    if decided(env_theme) {
        return None;
    }
    osc.or_else(|| colorfgbg.and_then(from_colorfgbg))
}

/// The colour the hint row's `⚡︎` is said in while Ultra mode is on: one
/// yellow on either screen (`appendSessionStatusSegments`, `render.zig:396-400`,
/// `c1db919`), `38;2;255;204;0` where upstream believes in truecolor and
/// `38;5;220` where it does not.
///
/// **Upstream's own rule** (`truecolorSupportedForValues`,
/// `theme_protocol.zig:84-93@481104fd`): a `COLORTERM` claim, else anything but Apple
/// Terminal -- so a terminal that claims nothing gets the 24-bit yellow, as
/// upstream's capture shows beside its 256-colour greys
/// (`fx-fast-astra-40x120-uf-on`). The one thing a claim of truecolor
/// changes, as upstream's builtins are (`render.zig:92-104,395@481104fd`): the
/// greys are `38;5` at every depth ([`Palette`]).
pub(crate) fn ultra_marker(colorterm: Option<&str>, term_program: Option<&str>) -> &'static str {
    let claimed =
        colorterm.is_some_and(|value| value.contains("truecolor") || value.contains("24bit"));
    if claimed || term_program != Some("Apple_Terminal") {
        ULTRA_TRUECOLOR
    } else {
        "\u{1b}[38;5;220m"
    }
}

/// [`ultra_marker`]'s answer for a terminal that claims nothing.
pub(crate) const ULTRA_TRUECOLOR: &str = "\u{1b}[38;2;255;204;0m";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_grey_is_spelt_as_upstreams() {
        // `fx_dark` and `fx_light`, `src/core/shared/theme.zig@481104fd`:
        // divider `:79,122`, hint `:80,123`, statusline `:81,124`, subtitle
        // `:83,126`, notice label `:84,127` and text `:85,128`, dim `:86,129`,
        // permission_auto `:99,142` (the activity row's), the file picker's
        // `approval_button_inactive_style` `:97,140` -- each a `38;5` (or
        // `48;5`) literal, at every depth.
        let dark = Palette { mode: Mode::Dark };
        let light = Palette { mode: Mode::Light };
        for (what, got, wanted) in [
            (
                "divider dark",
                dark.divider().to_string(),
                "\u{1b}[38;5;240m",
            ),
            (
                "divider light",
                light.divider().to_string(),
                "\u{1b}[38;5;250m",
            ),
            ("hint dark", dark.hint().to_string(), "\u{1b}[38;5;255m"),
            ("hint light", light.hint().to_string(), "\u{1b}[38;5;235m"),
            ("notice dark", dark.notice().to_string(), "\u{1b}[38;5;250m"),
            (
                "notice light",
                light.notice().to_string(),
                "\u{1b}[38;5;241m",
            ),
            (
                "activity dark",
                dark.activity().to_string(),
                "\u{1b}[38;5;252m",
            ),
            (
                "activity light",
                light.activity().to_string(),
                "\u{1b}[38;5;238m",
            ),
            (
                "statusline dark",
                dark.statusline().to_string(),
                "\u{1b}[38;5;245m",
            ),
            (
                "statusline light",
                light.statusline().to_string(),
                "\u{1b}[38;5;241m",
            ),
            ("dim dark", dark.dim().to_string(), "\u{1b}[38;5;245m"),
            ("dim light", light.dim().to_string(), "\u{1b}[38;5;247m"),
            (
                "selected dark",
                dark.selected(),
                "\u{1b}[48;5;239m\u{1b}[38;5;255m",
            ),
            (
                "selected light",
                light.selected(),
                "\u{1b}[48;5;251m\u{1b}[38;5;237m",
            ),
            (
                "subtitle dark",
                dark.subtitle().to_string(),
                "\u{1b}[1;38;5;255m",
            ),
            (
                "subtitle light",
                light.subtitle().to_string(),
                "\u{1b}[1;38;5;235m",
            ),
            (
                "topic dark",
                dark.notice_topic().to_string(),
                "\u{1b}[38;5;255m",
            ),
            (
                "topic light",
                light.notice_topic().to_string(),
                "\u{1b}[38;5;235m",
            ),
            (
                "heading dark",
                dark.notice_heading().to_string(),
                "\u{1b}[1;38;5;252m",
            ),
            (
                "heading light",
                light.notice_heading().to_string(),
                "\u{1b}[1;38;5;238m",
            ),
        ] {
            assert_eq!(got, wanted, "{what}");
        }
    }
    /// Every row kind a theme report reads ([`DocumentRow`]).
    const KINDS: [DocumentRow; 6] = [
        DocumentRow::Plain,
        DocumentRow::ToolGroup,
        DocumentRow::ToolStopped,
        DocumentRow::Answer,
        DocumentRow::Code,
        DocumentRow::Table,
    ];

    #[test]
    fn a_direct_grey_is_nobodys_on_any_row() {
        // Nothing this crate writes spells a grey `38;2`, as nothing of fx's
        // builtins does (`theme.zig:75-159@481104fd`), so a direct grey on the
        // screen -- any level of xterm's ramp -- is not this session's
        // painting, on any row, in either mode.
        for mode in [Mode::Dark, Mode::Light] {
            let palette = Palette { mode };
            for kind in KINDS {
                for step in 0..24u8 {
                    let level = 8 + step * 10;
                    assert_eq!(
                        palette.document_retint_in(kind, Color::Rgb(level, level, level)),
                        None,
                        "{mode:?} {kind:?} {level}"
                    );
                }
            }
        }
    }
    #[test]
    fn the_ultra_marker_follows_upstreams_truecolor_rule() {
        // `theme_protocol.zig:95-106`.
        assert_eq!(ultra_marker(None, None), ULTRA_TRUECOLOR);
        assert_eq!(ultra_marker(None, Some("ghostty")), ULTRA_TRUECOLOR);
        assert_eq!(
            ultra_marker(Some("truecolor"), Some("Apple_Terminal")),
            ULTRA_TRUECOLOR
        );
        assert_eq!(
            ultra_marker(None, Some("Apple_Terminal")),
            "\u{1b}[38;5;220m"
        );
    }

    #[test]
    fn an_osc_eleven_reply_is_light_above_half_luminance() {
        // theme_protocol.zig:11-40 -- luminance > 32768 is light.
        assert_eq!(
            parse_osc11("\u{1b}]11;rgb:ffff/ffff/ffff\u{1b}\\"),
            Some(Mode::Light)
        );
        assert_eq!(
            parse_osc11("\u{1b}]11;rgb:0000/0000/0000\u{1b}\\"),
            Some(Mode::Dark)
        );
        assert_eq!(
            parse_osc11("\u{1b}]11;rgb:1c1c/1c1c/1c1c\u{07}"),
            Some(Mode::Dark)
        );
        assert_eq!(parse_osc11("not a reply"), None);
    }

    #[test]
    fn colorfgbg_is_read_when_the_terminal_will_not_answer() {
        // theme_protocol.zig:68-76
        assert_eq!(from_colorfgbg("15;0"), Some(Mode::Dark));
        assert_eq!(from_colorfgbg("0;15"), Some(Mode::Light));
        assert_eq!(from_colorfgbg("nonsense"), None);
    }

    #[test]
    fn the_precedence_is_the_environment_then_the_query_then_colorfgbg_then_dark() {
        // theme_detection.zig:22-37
        assert_eq!(
            detect(Some("light"), Some(Mode::Dark), Some("15;0")),
            Mode::Light
        );
        assert_eq!(detect(None, Some(Mode::Light), Some("15;0")), Mode::Light);
        assert_eq!(detect(None, None, Some("0;15")), Mode::Light);
        assert_eq!(detect(None, None, None), Mode::Dark);
        assert_eq!(detect(Some("nonsense"), None, None), Mode::Dark);
    }

    #[test]
    fn no_color_counts_only_when_it_holds_something() {
        // `terminal_env.zig` "NO_COLOR counts only when it is set to something".
        let wants = |value: Option<&str>| wants_colours(value.map(OsStr::new));
        assert!(wants(None));
        assert!(wants(Some("")));
        assert!(!wants(Some("1")));
        assert!(!wants(Some("0")));
        // And a process nobody decided for -- every unit test -- draws them.
        assert!(colours_on());
    }

    #[test]
    fn a_mode_is_measured_only_when_the_terminal_gave_it() {
        // `theme_detection.zig:33-52@v0.0.21`, its `known`.
        let light = Some(Mode::Light);
        assert_eq!(measured(None, light, Some("15;0")), light);
        assert_eq!(measured(None, None, Some("0;15")), light);
        assert_eq!(measured(None, None, Some("nonsense")), None);
        assert_eq!(measured(None, None, None), None, "dark is only assumed");
        assert_eq!(measured(Some("light"), light, Some("0;15")), None);
        assert_eq!(measured(Some("nonsense"), light, None), light);
    }

    #[test]
    fn the_two_palettes_differ_and_both_end_a_run_the_same_way() {
        let dark = Palette { mode: Mode::Dark };
        let light = Palette { mode: Mode::Light };
        assert_eq!(dark.reset(), "\u{1b}[0m");
        assert_eq!(light.reset(), "\u{1b}[0m");
        assert_ne!(
            dark.hint(),
            light.hint(),
            "the two palettes paint identically"
        );
        assert_ne!(dark.divider(), light.divider());
        assert_ne!(dark.activity(), light.activity());
    }

    #[test]
    fn every_shade_is_upstreams_index() {
        // The greys are upstream's, by 256-colour index (`render.zig:28,29,34`
        // dark, `:70,71,76` light), spelt `38;5` as upstream's builtins are at
        // every depth (`theme.zig:75-159@481104fd`). Written out because that
        // claim is only checkable against the numbers: a transposed digit
        // reads as a plausible grey and shows up nowhere else.
        for (mode, role, index) in [
            (Mode::Dark, DIVIDER, 240u32),
            (Mode::Dark, HINT, 255),
            (Mode::Dark, NOTICE, 250),
            // `shimmer_runtime.zig:262-291` / `render.zig:55,86,105`: the
            // activity row's literal indices, pinned rather than derived.
            (Mode::Dark, ACTIVITY, 252),
            // `render.zig:29,71`: the answer text's own grey, which is the hint
            // row's number under a name of its own.
            (Mode::Dark, BODY, 255),
            (Mode::Light, DIVIDER, 250),
            (Mode::Light, HINT, 235),
            (Mode::Light, NOTICE, 241),
            (Mode::Light, ACTIVITY, 238),
            (Mode::Light, BODY, 235),
            // `theme.zig:86-88` / `:129-131`: an outcome notice's label.
            (Mode::Dark, LABEL, 252),
            (Mode::Light, LABEL, 238),
            // `theme.zig` `statusline_style` (`245` dark, `241` light): an
            // answered question's answer (`question_ui.zig:481`).
            (Mode::Dark, ANSWER, 245),
            (Mode::Light, ANSWER, 241),
            // `theme.zig:96` / `:139`: the file picker's marked row.
            (Mode::Dark, SELECTED, 255),
            (Mode::Light, SELECTED, 237),
        ] {
            assert_eq!(
                Palette { mode }.paint(role),
                format!("\u{1b}[38;5;{index}m"),
                "{mode:?} role {role}"
            );
        }
    }
    #[test]
    fn the_file_pickers_marked_row_is_a_grey_bar_behind_the_hint_grey() {
        // `theme.zig:96` dark and `:139` light, background first as upstream
        // writes it, `48;5`/`38;5` at every depth.
        for (mode, wanted) in [
            (Mode::Dark, "\u{1b}[48;5;239m\u{1b}[38;5;255m"),
            (Mode::Light, "\u{1b}[48;5;251m\u{1b}[38;5;237m"),
        ] {
            assert_eq!(Palette { mode }.selected(), wanted, "{mode:?}");
        }
        // A band colour: nothing the document holds is ever repainted into it.
        let dark = Palette { mode: Mode::Dark };
        assert_eq!(dark.document_retint(Color::Indexed(237)), None);
    }
    #[test]
    fn a_document_cell_is_retinted_from_either_mode_onto_the_one_in_force() {
        // Both sides map onto the mode the session is in, rather than old to
        // new: a chained pair would take a terminal reported dark, light and
        // dark again back to *light*, because the second report would find the
        // cells the first one never reached.
        //
        // The colours are literals on both sides -- what a cell holds and what
        // it is to be repainted in -- so nothing here is an expectation this
        // mapper computed about itself.
        let light = Palette { mode: Mode::Light };
        assert_eq!(
            light.document_retint(Color::Indexed(255)),
            Some("\u{1b}[38;5;235m"),
            "the dark answer grey was not taken to the light one"
        );
        assert_eq!(
            light.document_retint(Color::Indexed(250)),
            Some("\u{1b}[38;5;241m"),
            "the dark notice grey was not taken to the light one"
        );
        assert_eq!(
            light.document_retint(Color::Indexed(235)),
            None,
            "a cell already in the palette's own grey was rewritten"
        );
        let dark = Palette { mode: Mode::Dark };
        assert_eq!(
            dark.document_retint(Color::Indexed(235)),
            Some("\u{1b}[38;5;255m")
        );
        assert_eq!(
            dark.document_retint(Color::Indexed(241)),
            Some("\u{1b}[38;5;250m")
        );
        assert_eq!(dark.document_retint(Color::Indexed(255)), None);
    }

    #[test]
    fn an_answered_questions_answer_is_a_document_grey_a_theme_report_reaches() {
        // Upstream's `statusline_style` in both modes, literally: `245` dark and
        // `241` light (`theme.zig`), the hint row's numbers under the
        // document's name.
        let dark = Palette { mode: Mode::Dark };
        let light = Palette { mode: Mode::Light };
        assert_eq!(dark.answer(), "\u{1b}[38;5;245m");
        assert_eq!(light.answer(), "\u{1b}[38;5;241m");
        // On a row recorded as an answer, the cell is the answer's, both ways
        // -- not the quiet grey a dark `245` is on a plain row, nor the notice
        // grey a light `241` is.
        assert_eq!(
            light.document_retint_in(DocumentRow::Answer, Color::Indexed(245)),
            Some("\u{1b}[38;5;241m")
        );
        assert_eq!(
            dark.document_retint_in(DocumentRow::Answer, Color::Indexed(241)),
            Some("\u{1b}[38;5;245m")
        );
        assert_eq!(
            dark.document_retint_in(DocumentRow::Answer, Color::Indexed(245)),
            None
        );
        // And a plain row keeps the roles it always had: a dark `245` is a
        // summary's, a light `241` a notice's.
        assert_eq!(
            light.document_retint_in(DocumentRow::Plain, Color::Indexed(245)),
            Some("\u{1b}[38;5;247m")
        );
        assert_eq!(
            dark.document_retint_in(DocumentRow::Plain, Color::Indexed(241)),
            Some("\u{1b}[38;5;250m")
        );
        // A colour this crate did not paint on an answer row is left alone.
        assert_eq!(
            light.document_retint_in(DocumentRow::Answer, Color::Indexed(250)),
            None
        );
    }

    #[test]
    fn a_code_and_stopped_rows_recolour_their_highlighter_greys_as_fx() {
        // The highlighter paints a code block and a command's words
        // (`theme.zig:107-115,150-158@481104fd`); fx draws a block again in
        // the new theme (`transcript_blocks.zig:2023-2029`) and rewrites a
        // cancelled call's own line through its token table
        // (`store.zig:3745-3750`) whatever the terminal claimed. A tool
        // group's rows are not recoloured at all: they are drawn again
        // (`a_tool_groups_rows_answer_no_colour`).
        let light = Palette { mode: Mode::Light };
        let dark = Palette { mode: Mode::Dark };
        for (row, from, to) in [
            (DocumentRow::Code, 245, "\u{1b}[38;5;243m"),
            (DocumentRow::Code, 252, "\u{1b}[38;5;238m"),
            (DocumentRow::Code, 250, "\u{1b}[38;5;241m"),
            (DocumentRow::ToolStopped, 252, "\u{1b}[38;5;238m"),
        ] {
            assert_eq!(
                light.document_retint_in(row, Color::Indexed(from)),
                Some(to),
                "{row:?} {from}"
            );
        }
        for (row, from, to) in [
            (DocumentRow::Code, 243, "\u{1b}[38;5;245m"),
            (DocumentRow::Code, 238, "\u{1b}[38;5;252m"),
            (DocumentRow::Code, 241, "\u{1b}[38;5;250m"),
            (DocumentRow::ToolStopped, 238, "\u{1b}[38;5;252m"),
        ] {
            assert_eq!(
                dark.document_retint_in(row, Color::Indexed(from)),
                Some(to),
                "{row:?} {from}"
            );
        }
        // A table keeps what it was drawn in (`store.zig:3758`), and a link
        // is nobody's grey.
        for index in [255, 235, 245, 252] {
            assert_eq!(
                light.document_retint_in(DocumentRow::Table, Color::Indexed(index)),
                None,
                "{index}"
            );
        }
        assert_eq!(light.document_retint(Color::Indexed(75)), None);
    }

    #[test]
    fn a_tool_groups_rows_answer_no_colour() {
        // fx projects a tool group again in the new theme on a switch
        // (`tool_group_projection.zig:558-640`, the command through
        // `highlightCommandPhrase` in `shared_theme.current()`, `:742-784`,
        // `@481104fd`); it never recolours what the row holds. No rule over a
        // cell's colour could: a light string's 241 and a dark comment's 245
        // are the statusline's own greys in that mode (`p5-toolgroup-retint`).
        // So the row's cells answer nothing here, in either mode or notation
        // -- the row is drawn again from its writer's drawings
        // (`super::super::grid::Grid::retint_document`).
        for mode in [Mode::Dark, Mode::Light] {
            let palette = Palette { mode };
            for index in [235, 238, 241, 243, 245, 247, 250, 252, 255] {
                let level = 8 + (index - 232) * 10;
                for colour in [Color::Indexed(index), Color::Rgb(level, level, level)] {
                    assert_eq!(
                        palette.document_retint_in(DocumentRow::ToolGroup, colour),
                        None,
                        "{mode:?} {colour:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn a_stopped_calls_line_moves_through_upstreams_token_table() {
        // fx does not project a cancelled call's own line again: it draws the
        // entry's own bytes (`tool_group_projection.zig:649-664@481104fd`),
        // which a switch rewrites through the builtin token table
        // (`store.zig:3745-3750`, pairs `:3784-3800`: 255/235, 252/238,
        // 250/241, 245/247), whatever the terminal claims. So the argument's
        // 245 (and a comment drawn dark in it) goes to 247 on light and back,
        // and a comment drawn light (243, in no pair) stays
        // (`p5-toolstop-retint`, `p5-toolstop-retint-light`, and their `-tc`).
        let light = Palette { mode: Mode::Light };
        let dark = Palette { mode: Mode::Dark };
        for (palette, from, to) in [
            (light, 245, Some("\u{1b}[38;5;247m")),
            (light, 250, Some("\u{1b}[38;5;241m")),
            (light, 252, Some("\u{1b}[38;5;238m")),
            (light, 255, Some("\u{1b}[38;5;235m")),
            (light, 243, None),
            (light, 247, None),
            (dark, 247, Some("\u{1b}[38;5;245m")),
            (dark, 241, Some("\u{1b}[38;5;250m")),
            (dark, 238, Some("\u{1b}[38;5;252m")),
            (dark, 243, None),
            (dark, 245, None),
        ] {
            assert_eq!(
                palette.document_retint_in(DocumentRow::ToolStopped, Color::Indexed(from)),
                to,
                "{:?} {from}",
                palette.mode
            );
        }
    }
    #[test]
    fn the_colours_this_crate_does_not_own_in_the_document_are_left_alone() {
        // The band's own roles are painted by the band's own frame, and the
        // user's echo and anything the terminal was already holding are
        // nobody's to repaint here: a retint that reached them would rewrite a
        // shell's output in xfx's greys. (The activity row's 252/238 is no
        // longer foreign to the document: it is an outcome notice's label
        // too, and `an_outcome_notices_label_is_retinted_like_the_rest` holds
        // that half.)
        let light = Palette { mode: Mode::Light };
        for foreign in [
            Color::Default,
            Color::Indexed(240), // the divider's
            Color::Indexed(244),
            Color::Indexed(31),
            Color::Rgb(1, 2, 3),
        ] {
            assert_eq!(
                light.document_retint(foreign),
                None,
                "{foreign:?} was treated as a colour this crate painted"
            );
        }
    }

    #[test]
    fn an_outcome_notices_label_is_retinted_like_the_rest() {
        // `✗ command:` is written in the label grey -- 252 dark, 238 light
        // (`theme.zig:86-88`, `:129-131`) -- and a terminal that changes its
        // background mid-session must find it. Literals on both sides, as
        // above.
        let light = Palette { mode: Mode::Light };
        let dark = Palette { mode: Mode::Dark };
        assert_eq!(dark.notice_label(), "\u{1b}[38;5;252m");
        assert_eq!(light.notice_label(), "\u{1b}[38;5;238m");
        assert_eq!(
            light.document_retint(Color::Indexed(252)),
            Some("\u{1b}[38;5;238m")
        );
        assert_eq!(
            dark.document_retint(Color::Indexed(238)),
            Some("\u{1b}[38;5;252m")
        );
        assert_eq!(light.document_retint(Color::Indexed(238)), None);
        // The bold heading is the same grey, so the retint above is its too;
        // the bold is a separate attribute the retint leaves where it is.
        assert_eq!(dark.notice_heading(), "\u{1b}[1;38;5;252m");
        assert_eq!(light.notice_heading(), "\u{1b}[1;38;5;238m");
    }

    #[test]
    fn the_document_body_reads_against_the_background_the_session_is_on() {
        // What a transcript row is painted with, and the one thing about it
        // this module decides: the two modes must not paint it the same, or a
        // light terminal gets the dark palette's pale greys on white. The
        // answer itself carries no palette colour; the rows this palette
        // paints in the document are xfx's own lines and a turn's summary.
        let dark = Palette { mode: Mode::Dark };
        let light = Palette { mode: Mode::Light };
        assert_eq!(dark.notice(), "\u{1b}[38;5;250m");
        assert_eq!(light.notice(), "\u{1b}[38;5;241m");
        assert_ne!(dark.notice(), light.notice());
        assert_eq!(dark.dim(), "\u{1b}[38;5;245m");
        assert_eq!(light.dim(), "\u{1b}[38;5;247m");
        assert_ne!(dark.dim(), light.dim());
    }

    #[test]
    fn the_highlighters_word_grey_is_the_command_role_in_both_modes() {
        // The role a theme report repaints a command's words by has to be the
        // grey the highlighter painted them in, or the report would skip them.
        for (mode, light) in [(Mode::Dark, false), (Mode::Light, true)] {
            let palette = Palette { mode };
            let syntax = crate::markdown::theme::builtin(light).syntax;
            for style in [
                &syntax.keyword_style,
                &syntax.function_style,
                &syntax.variable_style,
                &syntax.operator_style,
            ] {
                assert_eq!(palette.paint(COMMAND), style.as_ref(), "{mode:?}");
            }
        }
    }

    #[test]
    fn the_highlighters_quieter_greys_are_the_code_rows_roles_in_both_modes() {
        // A code block's row is repainted by the roles [`DocumentRow::Code`]
        // names, so each of them has to be the grey the highlighter painted
        // with -- or a report would skip the cell or move it to another's.
        for (mode, light) in [(Mode::Dark, false), (Mode::Light, true)] {
            let palette = Palette { mode };
            let syntax = crate::markdown::theme::builtin(light).syntax;
            assert_eq!(
                palette.paint(COMMENT),
                syntax.comment_style.as_ref(),
                "{mode:?}"
            );
            assert_eq!(
                palette.paint(NOTICE),
                syntax.string_style.as_ref(),
                "{mode:?}"
            );
            assert_eq!(
                palette.paint(NOTICE),
                syntax.number_style.as_ref(),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_code_blocks_row_answers_its_colours_as_the_highlighters() {
        // fx v0.0.16 draws a code block again in the new theme on a switch
        // (`transcript_blocks.zig:2023-2029`, `app_render_runtime.zig:509`),
        // so its dark comment goes to the light comment grey, 243 -- not to
        // the 247 a turn's summary, the same dark 245, goes to.
        let light = Palette { mode: Mode::Light };
        let dark = Palette { mode: Mode::Dark };
        assert_eq!(
            light.document_retint_in(DocumentRow::Code, Color::Indexed(245)),
            Some("\u{1b}[38;5;243m")
        );
        assert_eq!(
            dark.document_retint_in(DocumentRow::Code, Color::Indexed(243)),
            Some("\u{1b}[38;5;245m")
        );
        // A keyword, and a string or a number.
        assert_eq!(
            light.document_retint_in(DocumentRow::Code, Color::Indexed(252)),
            Some("\u{1b}[38;5;238m")
        );
        assert_eq!(
            dark.document_retint_in(DocumentRow::Code, Color::Indexed(238)),
            Some("\u{1b}[38;5;252m")
        );
        assert_eq!(
            light.document_retint_in(DocumentRow::Code, Color::Indexed(250)),
            Some("\u{1b}[38;5;241m")
        );
        assert_eq!(
            dark.document_retint_in(DocumentRow::Code, Color::Indexed(241)),
            Some("\u{1b}[38;5;250m")
        );
        // Already in the grey in force, and a grey the highlighter never paints.
        assert_eq!(
            light.document_retint_in(DocumentRow::Code, Color::Indexed(243)),
            None
        );
        assert_eq!(
            light.document_retint_in(DocumentRow::Code, Color::Indexed(255)),
            None
        );
        // A plain row keeps the summary's rule.
        assert_eq!(
            light.document_retint_in(DocumentRow::Plain, Color::Indexed(245)),
            Some("\u{1b}[38;5;247m")
        );
    }

    #[test]
    fn an_answers_inline_code_is_retinted_as_the_body_grey() {
        // Inline code is the brightest neutral since fx v0.0.16 (`5e32bce2`):
        // 255 dark and 235 light, the body grey's numbers, which upstream's
        // retint table already maps to each other (`store.zig:3784-3800`).
        // On a plain row -- prose, a list item, a heading -- the body role
        // carries it across a switch both ways. A table cell's is not on a
        // plain row (`a_tables_row_keeps_the_colours_it_was_drawn_in`).
        use crate::markdown::theme::{FX_DARK, FX_LIGHT};
        let light = Palette { mode: Mode::Light };
        let dark = Palette { mode: Mode::Dark };
        assert_eq!(FX_DARK.inline_code_open, "\u{1b}[38;5;255m");
        assert_eq!(FX_LIGHT.inline_code_open, "\u{1b}[38;5;235m");
        assert_eq!(
            light.document_retint(Color::Indexed(255)),
            Some(FX_LIGHT.inline_code_open.as_ref())
        );
        assert_eq!(
            dark.document_retint(Color::Indexed(235)),
            Some(FX_DARK.inline_code_open.as_ref())
        );
    }

    #[test]
    fn a_tables_row_keeps_the_colours_it_was_drawn_in() {
        // fx v0.0.16 does not recolour a table on a theme switch: its cells
        // were styled when the table was added (`store.zig:3758`,
        // `block_render.zig:458`). So nothing on a table's row is a cell to
        // repaint -- not its inline code in either mode's grey, not a link,
        // not a grey another row kind would move.
        for mode in [Mode::Dark, Mode::Light] {
            let palette = Palette { mode };
            for index in [255, 235, 245, 247, 250, 241, 252, 238, 75, 25] {
                assert_eq!(
                    palette.document_retint_in(DocumentRow::Table, Color::Indexed(index)),
                    None,
                    "{mode:?} {index}"
                );
            }
        }
    }

    #[test]
    fn a_rows_colours_are_answered_as_the_kind_its_writer_recorded() {
        // The row's kind is recorded when it is written (the group's
        // `kinds`), not read off its first cell -- which is what let a
        // question's `▪ Cancelled` row, in the outcome grey, pass for a tool
        // group's stopped call. A group's own rows answer nothing: they are
        // drawn again.
        let light = Palette { mode: Mode::Light };
        assert_eq!(
            light.document_retint_in(DocumentRow::ToolGroup, Color::Indexed(245)),
            None
        );
        assert_eq!(
            light.document_retint_in(DocumentRow::Plain, Color::Indexed(245)),
            Some("\u{1b}[38;5;247m")
        );
        // A cancelled call's argument is drawn 245 on either screen
        // (`tool_stdout_style`), and a switch to light takes it to 247 as
        // upstream's token table does (`p5-toolstop-retint`, `light`).
        assert_eq!(
            light.document_retint_in(DocumentRow::ToolStopped, Color::Indexed(245)),
            Some("\u{1b}[38;5;247m")
        );
    }
}
