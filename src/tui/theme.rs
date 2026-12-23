//! What a colour is called, what a theme makes of it, and which way round the
//! terminal is.
//!
//! A band drawn at the bottom of the terminal's *normal* buffer shares the
//! screen with the user's shell, so its rows have to read against a background
//! this process did not choose and cannot see. Two things can say what that
//! background is, and they are consulted in the order of how much each one
//! knows (`theme_detection.zig:22-37`):
//!
//! 1. The terminal's own answer to an `OSC 11` background query ([`QUERY`]),
//!    read back off standard input before [`super::probe::DEADLINE`].
//! 2. `COLORFGBG`, which some terminals export and most do not.
//!
//! and when neither says anything, **dark** -- the assumption the terminal
//! world defaults to, and the one upstream falls back on
//! (`theme_detection.zig:36`). The query is not asked at all of a terminal
//! whose user picked `light` or `dark` ([`super::theme_command`]). When it *is*
//! asked it shares one read with the launch's cursor report ([`super::probe`])
//! rather than opening a second one: see [`QUERY`] for why that is exact
//! rather than merely cheaper.
//!
//! The mode a session **starts** in does not stay: a terminal whose user
//! switches their system theme mid-session says so, and this module carries
//! that half of the protocol too -- mode 2031 asks to be told
//! ([`super::term::MODE_SET`]), [`MODE_QUERY`] asks outright, and
//! [`notification`] reads the answer either arrives as. What is *not* here is
//! upstream's live RGB monitor (`theme_monitor.zig`): a notification carries a
//! [`Mode`] and nothing else, so a session following one is following which way
//! round the terminal is rather than re-reading its background colour.
//!
//! # Slots
//!
//! A painter writes the **name** of a colour ([`Slot::tag`], through
//! [`Palette`]), and [`Pen`] puts the shown theme's style in its place where a
//! row is written ([`super::frame::row_text`]), the one door every row leaves
//! by. So a row drawn once is right under every theme after it, whatever keeps
//! it -- the document, a table, a tool group, Ctrl-O -- and a change of theme
//! is [`show`] and a repaint. fx writes its colours into the row and rewrites
//! them there (`theme_retint.zig`), which is why some of what fx leaves in the
//! old colours follows here (`docs/parity.md`).

use std::cell::RefCell;
use std::ffi::OsStr;
use std::sync::OnceLock;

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

/// The variable that names the theme over the setting.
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

/// A colour as a theme names it: 8 bits a channel, or one of the terminal's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ink {
    /// One of xterm's 256.
    Indexed(u8),
    Rgb(u8, u8, u8),
    /// One of the terminal's own sixteen, `30`-`37` and `90`-`97`.
    Own(u8),
    /// The terminal's own text colour.
    Text,
}

impl Ink {
    /// Its parameters after `38` or `48`; `truecolor` false takes a direct
    /// colour to the nearest of the 256 (`writeColorParam`, `theme.zig:826`).
    fn parameters(self, background: bool, truecolor: bool) -> String {
        let ground = if background { 48 } else { 38 };
        match self {
            Self::Indexed(index) => format!("{ground};5;{index}"),
            Self::Rgb(r, g, b) if truecolor => format!("{ground};2;{r};{g};{b}"),
            Self::Rgb(r, g, b) => format!("{ground};5;{}", nearest_indexed(r, g, b)),
            Self::Own(code) if background => (code + 10).to_string(),
            Self::Own(code) => code.to_string(),
            Self::Text if background => "49".to_string(),
            Self::Text => "39".to_string(),
        }
    }
}

/// The levels of the 6x6x6 cube in xterm's 256.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The nearest of xterm's 256 to a direct colour, in the cube or on the grey
/// ramp (`rgbToAnsi256`, `theme.zig:797-815@v0.0.21`). The cube wins a tie.
pub(crate) fn nearest_indexed(r: u8, g: u8, b: u8) -> u8 {
    let level = |v: u8| {
        let mut best = 0usize;
        for (index, &cube) in CUBE.iter().enumerate() {
            if cube.abs_diff(v) < CUBE[best].abs_diff(v) {
                best = index;
            }
        }
        best
    };
    let distance = |other: [u8; 3]| -> u32 {
        [r, g, b]
            .iter()
            .zip(other)
            .map(|(&a, b)| u32::from(a.abs_diff(b)).pow(2))
            .sum()
    };
    let [ri, gi, bi] = [r, g, b].map(level);
    let average = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let step = (average.saturating_sub(8) / 10).min(23) as u8;
    let grey = 8 + step * 10;
    if distance([grey; 3]) < distance([CUBE[ri], CUBE[gi], CUBE[bi]]) {
        return 232 + step;
    }
    (16 + 36 * ri + 6 * gi + bi) as u8
}

/// The colour one of xterm's 256 is; `None` for the first sixteen, which are
/// the terminal's own.
pub(crate) fn indexed(index: u8) -> Option<[u8; 3]> {
    match index {
        0..=15 => None,
        16..=231 => {
            let at = usize::from(index - 16);
            Some([at / 36, at / 6 % 6, at % 6].map(|level| CUBE[level]))
        }
        232..=255 => Some([8 + (index - 232) * 10; 3]),
    }
}

/// What a theme draws one slot in. Colours and four attributes and nothing
/// else, so whatever a theme file held, what comes out of it is an SGR this
/// module spelt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Style {
    pub(crate) fg: Option<Ink>,
    pub(crate) bg: Option<Ink>,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) reverse: bool,
}

impl Style {
    pub(crate) const fn ink(fg: Ink) -> Self {
        Self {
            fg: Some(fg),
            bg: None,
            bold: false,
            italic: false,
            reverse: false,
        }
    }

    pub(crate) const fn strong(fg: Ink) -> Self {
        Self {
            bold: true,
            ..Self::ink(fg)
        }
    }

    /// The sequences that switch it on: its background, then the rest, the
    /// order fx's own theme writes the marked row of a list in. Without
    /// `colours`, its attributes alone.
    fn open(&self, colours: bool, truecolor: bool) -> String {
        let mut out = String::new();
        if let (true, Some(bg)) = (colours, self.bg) {
            out = format!("\u{1b}[{}m", bg.parameters(true, truecolor));
        }
        let mut rest: Vec<String> = Vec::new();
        for (on, code) in [(self.bold, "1"), (self.italic, "3"), (self.reverse, "7")] {
            if on {
                rest.push(code.to_string());
            }
        }
        if let (true, Some(fg)) = (colours, self.fg) {
            rest.push(fg.parameters(false, truecolor));
        }
        if !rest.is_empty() {
            out.push_str(&format!("\u{1b}[{}m", rest.join(";")));
        }
        out
    }
}

/// Writes down the slots once: the variant, the number its name is written
/// as, and the key a theme file calls it by -- nothing for one xfx derives.
macro_rules! slots {
    ($($(#[$doc:meta])* $slot:ident = $code:literal, $key:literal;)*) => {
        /// What a painter names a colour by. Upstream's `Theme` and
        /// `SyntaxPalette` fields (`theme.zig:49-111@v0.0.21`), which a theme
        /// gives a style each, and three more a theme does not set.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub(crate) enum Slot {
            $($(#[$doc])* $slot = $code,)*
        }

        impl Slot {
            pub(crate) const ALL: &'static [Slot] = &[$(Slot::$slot,)*];

            /// The slot's **name** as a painter writes it: an SGR no terminal
            /// has a meaning for. [`Pen`] puts the shown theme's style in its
            /// place where a row is written, so a row drawn once is right
            /// under every theme after it, and one that slipped past is
            /// refused by `super::check` rather than sent.
            pub(crate) const fn tag(self) -> &'static str {
                match self {
                    $(Slot::$slot => concat!("\u{1b}[38;9;", $code, "m"),)*
                }
            }

            /// What a theme file calls it (`color_slot_names` and
            /// `syntax_slot_names`, `theme.zig:1140-1147`).
            pub(crate) const fn key(self) -> &'static str {
                match self {
                    $(Slot::$slot => $key,)*
                }
            }
        }
    };
}

slots! {
    /// Rules and separators in menus and review screens.
    Divider = 0, "divider";
    Hint = 1, "hint";
    Statusline = 2, "statusline";
    /// A permission question's titles and its marked choice.
    Tag = 3, "tag";
    Subtitle = 4, "subtitle";
    NoticeLabel = 5, "system_notice_label";
    NoticeText = 6, "system_notice_text";
    /// Secondary text: a turn's summary, an unmarked row of a list.
    Dim = 7, "dim";
    Warning = 8, "warning";
    Green = 9, "green";
    Red = 10, "red";
    DiffAdded = 11, "diff_added";
    DiffRemoved = 12, "diff_removed";
    DiffAddedWord = 13, "diff_added_word";
    DiffRemovedWord = 14, "diff_removed_word";
    DiffAddedMarker = 15, "diff_added_marker";
    DiffRemovedMarker = 16, "diff_removed_marker";
    /// The bar behind the marked row of a picker.
    Bar = 17, "approval_button_inactive";
    /// The marked row of a menu.
    Selected = 18, "selected_completion";
    PermissionAuto = 19, "permission_auto";
    /// The activity row's mark.
    Accent = 20, "accent";
    CardMarker = 21, "user_card_marker";
    CardAccent = 22, "user_card_accent";
    InlineCode = 23, "inline_code";
    TaskCompleted = 24, "task_completed";
    Heading = 25, "heading";
    Quote = 26, "quote";
    ListMarker = 27, "list_marker";
    Rule = 28, "rule";
    ToolStdout = 29, "tool_stdout";
    ToolStderr = 30, "tool_stderr";
    Link = 31, "link";
    Agent1 = 32, "agent_1";
    Agent2 = 33, "agent_2";
    Agent3 = 34, "agent_3";
    Agent4 = 35, "agent_4";
    Agent5 = 36, "agent_5";
    Agent6 = 37, "agent_6";
    Keyword = 38, "keyword";
    Text = 39, "string";
    Number = 40, "number";
    Comment = 41, "comment";
    Function = 42, "function";
    Variable = 43, "variable";
    Operator = 44, "operator";
    Constant = 45, "constant";
    Type = 46, "type";
    Punctuation = 47, "punctuation";
    /// A name called in code: `function` where a theme set it
    /// (`code_function_style`, `theme.zig:52-55`).
    Call = 48, "";
    /// A failed call and why: `red` where a theme set it, else `dim`
    /// (`failureStyle`, `render.zig:112-119@v0.0.21`).
    Failure = 49, "";
    /// The topic of a notice that reports no outcome: `system_notice_label`
    /// at the normal weight (`notice_label_weight`,
    /// `transcript_blocks.zig:3340@v0.0.21`).
    Topic = 50, "";
}

const SLOTS: usize = Slot::ALL.len();

impl Slot {
    /// Whether it is one of the ten a `syntax` section sets.
    pub(crate) fn is_syntax(self) -> bool {
        (Self::Keyword as u8..=Self::Punctuation as u8).contains(&(self as u8))
    }

    /// Whether its colour takes the place of the dim it is drawn on
    /// (`mark(.dim)`, `ansi.zig:41-47@v0.0.21`).
    fn lifts_dim(self) -> bool {
        matches!(self, Self::Quote | Self::ListMarker | Self::Rule)
    }

    /// Whether it draws lines and never a word: rules, a table's borders and
    /// the rail of a quote.
    pub(crate) fn is_a_line(self) -> bool {
        matches!(self, Self::Divider | Self::Quote | Self::Rule)
    }

    /// Whether it is what a list draws its chosen row in.
    fn marks_the_chosen(self) -> bool {
        matches!(self, Self::Bar | Self::Selected | Self::Tag)
    }

    /// The slot a tag's number names.
    fn of(code: &str) -> Option<Self> {
        Self::ALL.get(code.parse::<usize>().ok()?).copied()
    }
}

/// A theme: a style for each slot it sets, and what it says of the terminal
/// itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Theme {
    /// Which way round of terminal it is for.
    pub(crate) mode: Mode,
    styles: [Option<Style>; SLOTS],
    /// False draws code without colours (`syntax: false`).
    pub(crate) highlight: bool,
    /// The terminal's own text and background while the theme shows, where
    /// it sets them.
    pub(crate) foreground: Option<[u8; 3]>,
    pub(crate) background: Option<[u8; 3]>,
}

/// fx's own theme on a dark screen and on a light one, each slot by its index
/// in xterm's 256 (`fx_dark`, `fx_light`, `theme.zig:114-207@v0.0.21`).
/// `heading`, `quote`, `list_marker`, `rule`, the diff words, the agents,
/// `type` and `punctuation` are left out in both.
const OWN: &[(Slot, u8, u8)] = &[
    (Slot::Divider, 240, 250),
    (Slot::Hint, 255, 235),
    (Slot::Statusline, 245, 241),
    (Slot::NoticeText, 250, 241),
    (Slot::Dim, 245, 247),
    (Slot::Warning, 252, 238),
    (Slot::Green, 252, 238),
    (Slot::Red, 252, 238),
    (Slot::DiffAdded, 252, 238),
    (Slot::DiffRemoved, 252, 238),
    (Slot::PermissionAuto, 252, 238),
    (Slot::Accent, 252, 238),
    (Slot::CardMarker, 255, 235),
    (Slot::CardAccent, 252, 238),
    (Slot::InlineCode, 255, 235),
    (Slot::TaskCompleted, 252, 238),
    (Slot::ToolStdout, 245, 245),
    (Slot::ToolStderr, 252, 252),
    (Slot::Link, 75, 25),
    (Slot::Keyword, 252, 238),
    (Slot::Text, 250, 241),
    (Slot::Number, 250, 241),
    (Slot::Comment, 245, 243),
    (Slot::Function, 252, 238),
    (Slot::Variable, 252, 238),
    (Slot::Operator, 252, 238),
    (Slot::Constant, 250, 241),
];

/// The four of them that are bold: 255 on dark, 235 on light.
const OWN_STRONG: &[Slot] = &[Slot::Tag, Slot::Subtitle, Slot::NoticeLabel, Slot::Selected];

/// The signs of a diff once a theme is picked (`theme.zig:133-136`).
const ADDED: Ink = Ink::Rgb(48, 164, 108);
const REMOVED: Ink = Ink::Rgb(229, 72, 77);

/// `off`: the terminal's own sixteen colours (`offParams`,
/// `theme.zig:216-243@v0.0.21`).
const OFF: &[(Slot, Ink)] = &[
    (Slot::Hint, Ink::Text),
    (Slot::NoticeText, Ink::Text),
    (Slot::CardMarker, Ink::Text),
    (Slot::Operator, Ink::Text),
    (Slot::Punctuation, Ink::Text),
    (Slot::Variable, Ink::Text),
    (Slot::Divider, Ink::Own(90)),
    (Slot::Statusline, Ink::Own(90)),
    (Slot::Dim, Ink::Own(90)),
    (Slot::Quote, Ink::Own(90)),
    (Slot::ListMarker, Ink::Own(90)),
    (Slot::Rule, Ink::Own(90)),
    (Slot::ToolStdout, Ink::Own(90)),
    (Slot::Comment, Ink::Own(90)),
    (Slot::Warning, Ink::Own(33)),
    (Slot::Number, Ink::Own(33)),
    (Slot::Constant, Ink::Own(33)),
    (Slot::Agent3, Ink::Own(33)),
    (Slot::Green, Ink::Own(32)),
    (Slot::DiffAdded, Ink::Own(32)),
    (Slot::DiffAddedMarker, Ink::Own(32)),
    (Slot::Text, Ink::Own(32)),
    (Slot::TaskCompleted, Ink::Own(32)),
    (Slot::Agent2, Ink::Own(32)),
    (Slot::Red, Ink::Own(31)),
    (Slot::DiffRemoved, Ink::Own(31)),
    (Slot::DiffRemovedMarker, Ink::Own(31)),
    (Slot::ToolStderr, Ink::Own(31)),
    (Slot::Agent1, Ink::Own(31)),
    (Slot::PermissionAuto, Ink::Own(36)),
    (Slot::Accent, Ink::Own(36)),
    (Slot::CardAccent, Ink::Own(36)),
    (Slot::InlineCode, Ink::Own(36)),
    (Slot::Type, Ink::Own(36)),
    (Slot::Agent6, Ink::Own(36)),
    (Slot::Link, Ink::Own(34)),
    (Slot::Function, Ink::Own(34)),
    (Slot::Agent4, Ink::Own(34)),
    (Slot::Keyword, Ink::Own(35)),
    (Slot::Agent5, Ink::Own(35)),
];

impl Theme {
    /// fx's own theme for `mode`, which every other one starts from.
    pub(crate) fn own(mode: Mode) -> Self {
        let index = |dark, light| Ink::Indexed(if mode == Mode::Dark { dark } else { light });
        let mut theme = Self {
            mode,
            styles: [None; SLOTS],
            highlight: true,
            foreground: None,
            background: None,
        };
        for &(slot, dark, light) in OWN {
            theme.set(slot, Style::ink(index(dark, light)));
        }
        for &slot in OWN_STRONG {
            theme.set(slot, Style::strong(index(255, 235)));
        }
        theme.set(
            Slot::Bar,
            Style {
                bg: Some(index(239, 251)),
                ..Style::ink(index(255, 237))
            },
        );
        theme.set(Slot::DiffAddedMarker, Style::ink(ADDED));
        theme.set(Slot::DiffRemovedMarker, Style::ink(REMOVED));
        theme
    }

    /// `off`: the terminal's own colours, the same ones in either mode.
    pub(crate) fn off(mode: Mode) -> Self {
        let mut theme = Self::own(mode);
        for &(slot, ink) in OFF {
            theme.set(slot, Style::ink(ink));
        }
        for &slot in OWN_STRONG.iter().chain(&[Slot::Heading]) {
            theme.set(slot, Style::strong(Ink::Text));
        }
        theme.set(Slot::DiffAddedWord, Style::strong(Ink::Own(32)));
        theme.set(Slot::DiffRemovedWord, Style::strong(Ink::Own(31)));
        let bar = Style {
            reverse: true,
            ..Style::default()
        };
        theme.set(Slot::Bar, bar);
        theme
    }

    pub(crate) fn set(&mut self, slot: Slot, style: Style) {
        self.styles[slot as usize] = Some(style);
    }

    pub(crate) fn get(&self, slot: Slot) -> Option<Style> {
        self.styles[slot as usize]
    }
}

/// How the slots of one theme are written: what [`Pen`] reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Look {
    styles: [Option<Style>; SLOTS],
    truecolor: bool,
    terminal: TerminalColours,
}

/// The terminal's own text colour and background, where a theme sets them:
/// `None` leaves the one its user gave it.
pub(crate) type TerminalColours = [Option<[u8; 3]>; 2];

/// What to tell a terminal of one of the two: `10` or `11` with a colour, or
/// without one the reset that gives its user's back, `110` or `111`.
pub(crate) type ColourOrder = (u8, Option<[u8; 3]>);

/// The terminal's own colours as the shown theme wants them: its user's own
/// where colours are off (`screen_colors`, `terminal_diff.zig:173-181@v0.0.21`).
pub(crate) fn terminal_colours() -> TerminalColours {
    if !colours_on() {
        return [None; 2];
    }
    SHOWN.with_borrow(|shown| shown.look.terminal)
}

/// What takes a terminal that was told `was` to `wanted`.
pub(crate) fn colour_orders(was: TerminalColours, wanted: TerminalColours) -> Vec<ColourOrder> {
    [10, 11]
        .into_iter()
        .zip(was.into_iter().zip(wanted))
        .filter(|(_, (was, wanted))| was != wanted)
        .map(|(which, (_, wanted))| (which, wanted))
        .collect()
}

/// The orders on the wire.
pub(crate) fn spelled_orders(orders: &[ColourOrder]) -> String {
    orders
        .iter()
        .map(|(which, colour)| match colour {
            Some([r, g, b]) => format!("\u{1b}]{which};#{r:02x}{g:02x}{b:02x}\u{1b}\\"),
            None => format!("\u{1b}]1{which}\u{1b}\\"),
        })
        .collect()
}

impl Look {
    /// `theme` as a session draws it. `picked` is false for fx's own theme as
    /// it follows the terminal, whose diffs stay grey and whose failures stay
    /// quiet (`applyTheme`, `render.zig:155-167@v0.0.21`).
    pub(crate) fn of(theme: &Theme, picked: bool, truecolor: bool) -> Self {
        let own = Theme::own(theme.mode);
        let get = |slot| theme.get(slot);
        let changed = |slot| get(slot).filter(|style| Some(*style) != own.get(slot));
        let mut styles = theme.styles;
        let mut put = |slot: Slot, style| styles[slot as usize] = style;
        put(Slot::Call, changed(Slot::Function));
        put(Slot::Failure, changed(Slot::Red).or(get(Slot::Dim)));
        let topic = get(Slot::NoticeLabel).map(|label| Style {
            bold: false,
            ..label
        });
        put(Slot::Topic, topic);
        for marker in [Slot::DiffAddedMarker, Slot::DiffRemovedMarker] {
            put(marker, get(marker).filter(|_| picked));
        }
        if !theme.highlight {
            for &slot in Slot::ALL {
                if slot.is_syntax() || slot == Slot::Call {
                    put(slot, None);
                }
            }
        }
        Self {
            styles,
            truecolor,
            terminal: [theme.foreground, theme.background],
        }
    }

    /// `shown` in the place of `used`, for as long as a list marks it: a slot
    /// `used` leaves out stays out, because fx recolours what is on the screen
    /// and has nothing there to recolour (`tokens`, `theme_retint.zig`).
    pub(crate) fn over(used: &Theme, picked: bool, shown: &Theme, truecolor: bool) -> Self {
        let used = Self::of(used, picked, truecolor);
        let mut look = Self::of(shown, picked, truecolor);
        for (style, used) in look.styles.iter_mut().zip(used.styles) {
            if used.is_none() {
                *style = None;
            }
        }
        look
    }

    fn style(&self, slot: Slot) -> Option<&Style> {
        self.styles[slot as usize].as_ref()
    }
}

/// The look the rows are written in, and how many there have been.
struct Shown {
    look: Look,
    turn: u64,
}

thread_local! {
    /// The one theme on the screen. For the thread that paints, which is the
    /// loop's, because the painter, the grid and the output check read a row
    /// apart and have to read it alike ([`colours_on`]).
    static SHOWN: RefCell<Shown> = RefCell::new(Shown {
        look: Look::of(&Theme::own(Mode::Dark), false, true),
        turn: 0,
    });
}

/// Puts `look` in force for every row written from here on; false when it is
/// already.
pub(crate) fn show(look: Look) -> bool {
    SHOWN.with_borrow_mut(|shown| {
        if shown.look == look {
            return false;
        }
        shown.look = look;
        shown.turn += 1;
        true
    })
}

/// Which look is in force: a number that changes with it, for whatever keeps
/// what a row was laid as.
pub(crate) fn turn() -> u64 {
    SHOWN.with_borrow(|shown| shown.turn)
}

/// What one row has switched on, as its sequences are written for a terminal:
/// a slot's name becomes the shown theme's style, and what closes the slot
/// closes whatever that style switched on besides its colour.
///
/// Two layers, as they are on the page: the attributes a painter opened by
/// themselves (a heading's bold, a frame's dim), and the slot over them. A
/// slot that ends gives the layer under it back. One a theme leaves out draws
/// nothing at all, its close included, so whatever it stands in goes on.
#[derive(Debug, Default)]
pub(crate) struct Pen {
    /// `1` or `2`.
    intensity: Option<&'static str>,
    italic: bool,
    /// The slot that is on, and what the theme draws it in.
    slot: Option<(Slot, Style)>,
    /// A slot the theme leaves out was the last to open, so the next close is
    /// its own.
    empty: bool,
    /// A colour that is no slot's (the Ultra mark's) stands over it.
    own: bool,
}

impl Pen {
    /// Writes `sequence`, one SGR a painter wrote, as a terminal is to have it.
    pub(crate) fn write(&mut self, sequence: &str, colours: bool, out: &mut String) {
        SHOWN.with_borrow(|shown| self.write_in(sequence, colours, &shown.look, out));
    }

    fn write_in(&mut self, sequence: &str, colours: bool, look: &Look, out: &mut String) {
        let body = &sequence["\u{1b}[".len()..sequence.len() - "m".len()];
        let raw = |out: &mut String, parameters: &str| {
            let sequence = format!("\u{1b}[{parameters}m");
            if colours {
                out.push_str(&sequence);
            } else {
                out.push_str(&super::pacer::sgr_without_colour(&sequence));
            }
        };
        let mut parameters = body.split(';');
        while let Some(code) = parameters.next() {
            match code {
                "38" | "48" => {
                    let kind = parameters.next().unwrap_or_default();
                    let mut rest = parameters.clone();
                    let values: Vec<&str> = rest
                        .by_ref()
                        .take(if kind == "2" { 3 } else { 1 })
                        .collect();
                    parameters = rest;
                    if kind == "9" {
                        if let Some(slot) = values.first().and_then(|code| Slot::of(code)) {
                            let mut style = look.style(slot).copied().unwrap_or_default();
                            // With no colours a chosen row is told by its
                            // weight. fx has nothing there for the `@` list's.
                            style.bold |= !colours && slot.marks_the_chosen();
                            self.enter(slot, style, colours, look.truecolor, out);
                        }
                        continue;
                    }
                    self.own |= code == "38";
                    self.empty = false;
                    raw(out, &format!("{code};{kind};{}", values.join(";")));
                }
                "39" if std::mem::take(&mut self.empty) => {}
                "39" => {
                    if self.slot.is_none() && !self.own {
                        raw(out, code);
                    }
                    self.leave(&Style::default(), colours, out);
                    self.slot = None;
                }
                "0" | "" => {
                    *self = Self::default();
                    raw(out, code);
                }
                "1" | "2" => {
                    self.intensity = Some(if code == "1" { "1" } else { "2" });
                    raw(out, code);
                }
                "3" => {
                    self.italic = true;
                    raw(out, code);
                }
                "22" | "23" => {
                    let bold = code == "22";
                    if bold {
                        self.intensity = None;
                    } else {
                        self.italic = false;
                    }
                    raw(out, code);
                    // The slot's own goes on.
                    match &self.slot {
                        Some((_, style)) if bold && style.bold => raw(out, "1"),
                        Some((_, style)) if !bold && style.italic => raw(out, "3"),
                        _ => {}
                    }
                }
                _ => raw(out, code),
            }
        }
    }

    /// Switches from the slot that is on to `slot`, drawn in `style`.
    fn enter(
        &mut self,
        slot: Slot,
        style: Style,
        colours: bool,
        truecolor: bool,
        out: &mut String,
    ) {
        self.empty = style == Style::default();
        if self.empty {
            return;
        }
        self.leave(&style, colours, out);
        let opened = style.open(colours, truecolor);
        // A colour in the place of the dim it stands on. With no colours the
        // dim is what is left of it.
        let lifts = slot.lifts_dim() && colours;
        if lifts && self.intensity == Some("2") && !style.bold {
            out.push_str("\u{1b}[22m");
        }
        out.push_str(&opened);
        self.slot = Some((slot, style));
    }

    /// Switches off what the slot that is on switched on and `next` does not,
    /// and gives back the attributes under it.
    fn leave(&mut self, next: &Style, colours: bool, out: &mut String) {
        let coloured = std::mem::take(&mut self.own)
            || matches!(&self.slot, Some((_, was)) if was.fg.is_some());
        if coloured && next.fg.is_none() && colours {
            out.push_str("\u{1b}[39m");
        }
        let Some((slot, was)) = &self.slot else {
            return;
        };
        if was.bg.is_some() && next.bg.is_none() && colours {
            out.push_str("\u{1b}[49m");
        }
        if was.reverse && !next.reverse {
            out.push_str("\u{1b}[27m");
        }
        if was.bold && !next.bold {
            out.push_str("\u{1b}[22m");
        }
        if was.italic && !next.italic {
            out.push_str("\u{1b}[23m");
            if self.italic {
                out.push_str("\u{1b}[3m");
            }
        }
        let lifted = slot.lifts_dim() && colours;
        if (was.bold && !next.bold) || (lifted && self.intensity == Some("2")) {
            if let Some(intensity) = self.intensity {
                out.push_str(&format!("\u{1b}[{intensity}m"));
            }
        }
    }
}

/// `text` as a terminal is to have it, for a line that goes out past the rows.
pub(crate) fn drawn(text: &str) -> String {
    let mut pen = Pen::default();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\u{1b}') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match super::pacer::colour_at(rest) {
            Some(len) => {
                pen.write(&rest[..len], colours_on(), &mut out);
                rest = &rest[len..];
            }
            None => {
                out.push('\u{1b}');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The words of `written` a person could not tell from what they stand on:
/// under 3 to 1 on a terminal of `text` on `ground`, whose own colours the
/// bytes may change. A reader of its own, so that it shares nothing with what
/// it judges.
#[cfg(test)]
pub(crate) fn unreadable(written: &str, text: [u8; 3], ground: [u8; 3]) -> Vec<String> {
    let light = |[r, g, b]: [u8; 3]| {
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    };
    let indexed = |index: u8| match index {
        232..=255 => [8 + (index - 232) * 10; 3],
        16..=231 => {
            let at = index - 16;
            [at / 36, at / 6 % 6, at % 6].map(|level| [0, 95, 135, 175, 215, 255][level as usize])
        }
        _ => panic!("one of the terminal's own sixteen: {index}"),
    };
    let (user, mut own) = ([text, ground], [text, ground]);
    let mut shown: [Option<[u8; 3]>; 2] = [None; 2];
    let mut reverse = false;
    let mut found = Vec::new();
    let mut word = String::new();
    let mut rest = written;
    while let Some(first) = rest.chars().next() {
        if first.is_alphanumeric() {
            let mut colours = [shown[0].unwrap_or(own[0]), shown[1].unwrap_or(own[1])];
            if reverse {
                colours.reverse();
            }
            let [a, b] = colours.map(|colour| light(colour) + 0.05);
            if a.max(b) / a.min(b) < 3.0 {
                word.push(first);
            }
        } else if !word.is_empty() {
            found.push(std::mem::take(&mut word));
        }
        if let Some(string) = rest.strip_prefix("\u{1b}]") {
            let ends = ["\u{1b}\\", "\u{7}"].map(|end| string.find(end).map(|at| (at, end.len())));
            let (at, len) = ends.into_iter().flatten().min().expect("a string's end");
            for (which, name) in ["10", "11"].into_iter().enumerate() {
                let said = string[..at].strip_prefix(name);
                if let Some(hex) = said.and_then(|said| said.strip_prefix(";#")) {
                    let value = u32::from_str_radix(hex, 16)
                        .expect("a colour")
                        .to_be_bytes();
                    own[which] = [value[1], value[2], value[3]];
                }
                if string[..at] == format!("1{name}") {
                    own[which] = user[which];
                }
            }
            rest = &string[at + len..];
            continue;
        }
        let Some(sequence) = rest.strip_prefix("\u{1b}[") else {
            rest = &rest[first.len_utf8()..];
            continue;
        };
        let end = sequence
            .find(|end: char| ('@'..='~').contains(&end))
            .expect("a sequence's end");
        if sequence[end..].starts_with('m') {
            let mut codes = sequence[..end]
                .split(';')
                .map(|code| code.parse().unwrap_or(0));
            while let Some(code) = codes.next() {
                match code {
                    0 => (shown, reverse) = ([None; 2], false),
                    7 | 27 => reverse = code == 7,
                    39 | 49 => shown[usize::from(code == 49)] = None,
                    38 | 48 => {
                        let mut next = || codes.next().expect("a colour's part");
                        let colour = match next() {
                            2 => [next(), next(), next()],
                            _ => indexed(next()),
                        };
                        shown[usize::from(code == 48)] = Some(colour);
                    }
                    _ => {}
                }
            }
        }
        rest = &sequence[end + 1..];
    }
    found
}

/// Rows a painter made, as a terminal is to have them: for a test that holds
/// them to the sequences of a capture.
#[cfg(test)]
pub(crate) trait Drawn {
    fn drawn(self) -> Self;
}

#[cfg(test)]
impl Drawn for String {
    fn drawn(self) -> Self {
        drawn(&self)
    }
}

#[cfg(test)]
impl Drawn for Vec<String> {
    fn drawn(self) -> Self {
        self.iter().map(|row| drawn(row)).collect()
    }
}

/// `value`, once fx's own theme for `mode` is the one in force.
#[cfg(test)]
pub(crate) fn under<T>(mode: Mode, value: T) -> T {
    show(Look::of(&Theme::own(mode), false, true));
    value
}

/// The theme an answer is drawn in: the slots' names, so what a presenter
/// wrote is right under whatever theme the row is written in.
pub(crate) fn answer() -> crate::markdown::theme::Theme {
    use std::borrow::Cow::Borrowed;
    crate::markdown::theme::Theme {
        name: Borrowed("slots"),
        light: false,
        inline_code_open: Borrowed(Slot::InlineCode.tag()),
        task_completed_open: Borrowed(Slot::TaskCompleted.tag()),
        link_style: Borrowed(Slot::Link.tag()),
        heading_open: Borrowed(Slot::Heading.tag()),
        quote_open: Borrowed(Slot::Quote.tag()),
        list_marker_open: Borrowed(Slot::ListMarker.tag()),
        rule_open: Borrowed(Slot::Rule.tag()),
        added_marker_open: Borrowed(Slot::DiffAddedMarker.tag()),
        removed_marker_open: Borrowed(Slot::DiffRemovedMarker.tag()),
        syntax: crate::markdown::theme::SyntaxPalette {
            enabled: true,
            keyword_style: Borrowed(Slot::Keyword.tag()),
            string_style: Borrowed(Slot::Text.tag()),
            number_style: Borrowed(Slot::Number.tag()),
            comment_style: Borrowed(Slot::Comment.tag()),
            function_style: Borrowed(Slot::Function.tag()),
            variable_style: Borrowed(Slot::Variable.tag()),
            operator_style: Borrowed(Slot::Operator.tag()),
            constant_style: Borrowed(Slot::Constant.tag()),
            type_style: Borrowed(Slot::Type.tag()),
            punctuation_style: Borrowed(Slot::Punctuation.tag()),
            call_style: Borrowed(Slot::Call.tag()),
        },
    }
}

/// What a painter paints with: each accessor answers with the name of a slot
/// ([`Slot::tag`]), so a painter concatenates and never formats, and
/// [`reset`](Self::reset) ends a run. What a slot looks like is the shown
/// theme's to say, where the row is written ([`Pen`]).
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

/// What a row of the document is, **recorded with the row when it was
/// written** (`super::transcript::Append::kinds`, kept per line by
/// `super::grid::Grid`), for what later takes a group's rows off the screen
/// (`super::grid::Grid::collapsible_rows`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum DocumentRow {
    /// Every row that is none of the below.
    #[default]
    Plain,
    /// A tool group's header (`●`) or one of its call rows (`├`, `└`).
    ToolGroup,
    /// A stopped group's own line under it (`▪`).
    ToolStopped,
}

/// A tool group's row as its writer drew it, recorded with the row
/// ([`super::transcript::Append::redraws`], kept per line by
/// `super::grid::Grid`): what finds the row again when its words change
/// (`super::frame::Band::reword_rows`), and what it is once the rows under it
/// are gone.
///
/// Shared, not copied: a row is handed from the group to the transcript, the
/// append and the grid's two copies of the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Redraw {
    drawn: std::sync::Arc<str>,
    /// What the row is once the rows under it are collapsed away, for a
    /// group's header, which then counts what they said.
    folded: Option<std::sync::Arc<str>>,
}

impl Redraw {
    pub(crate) fn new(drawn: &str) -> Self {
        Self {
            drawn: drawn.into(),
            folded: None,
        }
    }

    /// The same row, which is `folded` once the rows under it go.
    pub(crate) fn folding_to(self, folded: &str) -> Self {
        Self {
            folded: Some(folded.into()),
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

    pub(crate) fn drawn(&self) -> &str {
        &self.drawn
    }

    /// The row changed by `cut` -- cut to the width it is written at
    /// (`super::transcript`'s `ellipsized`).
    pub(crate) fn map(&self, cut: impl Fn(&str) -> String) -> Self {
        Self {
            drawn: cut(&self.drawn).into(),
            folded: self.folded.as_deref().map(|row| cut(row).into()),
        }
    }
}

impl Palette {
    /// The rule between the document and the band.
    pub(crate) fn divider(&self) -> &'static str {
        Slot::Divider.tag()
    }

    /// The band's last row.
    pub(crate) fn hint(&self) -> &'static str {
        Slot::Hint.tag()
    }

    /// A refusal shown on that row.
    pub(crate) fn notice(&self) -> &'static str {
        Slot::NoticeText.tag()
    }

    /// The mark of the row a running turn adds above the rule.
    pub(crate) fn accent(&self) -> &'static str {
        Slot::Accent.tag()
    }

    /// What that row says, the mark of something that loads, and the hint
    /// row's word for a session that asks about little (`shimmer_runtime.zig:
    /// 599-613`, `row_text.zig:302`, `render.zig:430@v0.0.21`).
    pub(crate) fn activity(&self) -> &'static str {
        Slot::PermissionAuto.tag()
    }

    /// The rail of a message's card and the mark of a tool group.
    pub(crate) fn card(&self) -> &'static str {
        Slot::CardMarker.tag()
    }

    /// A skill's name inside a card.
    pub(crate) fn card_accent(&self) -> &'static str {
        Slot::CardAccent.tag()
    }

    /// The hint row's own text (`statusline_style`).
    pub(crate) fn statusline(&self) -> &'static str {
        Slot::Statusline.tag()
    }

    /// The mark of a call that did what it was asked, in the full transcript
    /// (`system_notice_text_style`).
    pub(crate) fn succeeded(&self) -> &'static str {
        Slot::NoticeText.tag()
    }

    /// A failed call and what it says ([`Slot::Failure`]).
    pub(crate) fn failure(&self) -> &'static str {
        Slot::Failure.tag()
    }

    /// Secondary text: the welcome line's version, a turn's summary.
    pub(crate) fn dim(&self) -> &'static str {
        Slot::Dim.tag()
    }

    /// What marks something the user stopped, a cancelled call's `▪`, and a
    /// notice that warns.
    pub(crate) fn warning(&self) -> &'static str {
        Slot::Warning.tag()
    }

    /// What a cancelled call's own line names it by.
    pub(crate) fn tool_output(&self) -> &'static str {
        Slot::ToolStdout.tag()
    }

    /// The mark and the topic of a notice that says something went well.
    pub(crate) fn success(&self) -> &'static str {
        Slot::Green.tag()
    }

    /// The mark and the topic of a notice that reports no outcome.
    pub(crate) fn notice_topic(&self) -> &'static str {
        Slot::Topic.tag()
    }

    /// The label of a row in an information panel, bold
    /// (`system_notice_label_style`, `theme.zig:127,175@v0.0.21`;
    /// `info_panel_presentation.zig:121`).
    pub(crate) fn notice_heading(&self) -> &'static str {
        Slot::NoticeLabel.tag()
    }

    /// An added line of a change, and the count of them.
    pub(crate) fn added(&self) -> &'static str {
        Slot::DiffAdded.tag()
    }

    /// A removed one.
    pub(crate) fn removed(&self) -> &'static str {
        Slot::DiffRemoved.tag()
    }

    /// The number and the sign of an added line, over what they stand in: a
    /// theme nobody picked leaves them as that.
    pub(crate) fn added_sign(&self) -> &'static str {
        Slot::DiffAddedMarker.tag()
    }

    /// And of a removed one.
    pub(crate) fn removed_sign(&self) -> &'static str {
        Slot::DiffRemovedMarker.tag()
    }

    /// The answer under an answered question, in the document's summary of a
    /// question batch (`statusline_style`, `question_ui.zig:481`).
    pub(crate) fn answer(&self) -> &'static str {
        Slot::Statusline.tag()
    }

    /// What went wrong: an error's mark and topic, a failed call's mark, a
    /// question that was refused, the hint row's warning that every permission
    /// check is off.
    pub(crate) fn danger(&self) -> &'static str {
        Slot::Red.tag()
    }

    /// What a permission question emphasises: the marked choice and the
    /// command it would run (`tag_style`).
    pub(crate) fn strong(&self) -> &'static str {
        Slot::Tag.tag()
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

    /// The marked row of the `@` file picker: a bar behind it
    /// (`approval_button_inactive_style`; `composeFilePickerOptionRow`,
    /// `picker_presentation.zig:827-849`). What ends it is [`Self::reset`],
    /// and `super::grid` closes every attribute before an `EL`, so the bar
    /// never bleeds into the rest of the row.
    pub(crate) fn selected(&self) -> String {
        Slot::Bar.tag().to_string()
    }

    /// A menu's title and its marked row, bold.
    pub(crate) fn subtitle(&self) -> &'static str {
        Slot::Selected.tag()
    }

    /// What ends a run, in either mode.
    pub(crate) fn reset(&self) -> &'static str {
        RESET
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
    let [red, green, blue] = channels(reply)?;
    // Each channel is at most `0xffff`, so the weighted sum is at most
    // `0xffff * 1000` and stays inside a `u32` without a widening step.
    let luminance = (red * 299 + green * 587 + blue * 114) / 1000;
    Some(if luminance > 32768 {
        Mode::Light
    } else {
        Mode::Dark
    })
}

/// The background itself, as a whole reply gives it.
pub(crate) fn reported_background(reply: &str) -> Option<[u8; 3]> {
    Some(channels(reply)?.map(|channel| (channel >> 8) as u8))
}

/// A reply's three channels, sixteen bits each.
fn channels(reply: &str) -> Option<[u32; 3]> {
    let body = reply.strip_prefix("\u{1b}]11;rgb:")?;
    let body = body
        .strip_suffix("\u{1b}\\")
        .or_else(|| body.strip_suffix('\u{07}'))?;
    let mut components = body.split('/');
    let mut channel = || component(components.next());
    let all = [channel()?, channel()?, channel()?];
    components.next().is_none().then_some(all)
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

/// The mode the terminal **said** it is in: its answer before what it exported
/// when it started, and `None` for one that said neither, which is drawn dark
/// (`Detection.known`, `theme_detection.zig:16-19,33-52@v0.0.21`).
pub(crate) fn measured(osc: Option<Mode>, colorfgbg: Option<&str>) -> Option<Mode> {
    osc.or_else(|| colorfgbg.and_then(from_colorfgbg))
}

/// The colour the hint row's `⚡︎` is said in while Ultra mode is on: one
/// yellow on either screen (`appendSessionStatusSegments`, `render.zig:396-400`,
/// `c1db919`), `38;2;255;204;0` where upstream believes in truecolor and
/// `38;5;220` where it does not.
///
/// So a terminal that claims nothing gets the 24-bit yellow ([`truecolor`]),
/// as upstream's capture shows beside its 256-colour greys
/// (`fx-fast-astra-40x120-uf-on`): fx's own theme is `38;5` at every depth.
pub(crate) fn ultra_marker(truecolor: bool) -> &'static str {
    if truecolor {
        ULTRA_TRUECOLOR
    } else {
        "\u{1b}[38;5;220m"
    }
}

/// Whether the terminal takes a direct colour, by upstream's own rule
/// (`truecolorSupportedForValues`, `theme_protocol.zig:84-93@481104fd`): a
/// `COLORTERM` claim, else anything but Apple Terminal.
pub(crate) fn truecolor(colorterm: Option<&str>, term_program: Option<&str>) -> bool {
    let claimed =
        colorterm.is_some_and(|value| value.contains("truecolor") || value.contains("24bit"));
    claimed || term_program != Some("Apple_Terminal")
}

/// [`ultra_marker`]'s answer for a terminal that claims nothing.
pub(crate) const ULTRA_TRUECOLOR: &str = "\u{1b}[38;2;255;204;0m";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ultra_marker_follows_upstreams_truecolor_rule() {
        // `theme_protocol.zig:95-106`.
        assert!(truecolor(None, None));
        assert!(truecolor(None, Some("ghostty")));
        assert!(truecolor(Some("truecolor"), Some("Apple_Terminal")));
        assert!(!truecolor(None, Some("Apple_Terminal")));
        assert_eq!(ultra_marker(true), ULTRA_TRUECOLOR);
        assert_eq!(ultra_marker(false), "\u{1b}[38;5;220m");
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
        assert_eq!(measured(light, Some("15;0")), light);
        assert_eq!(measured(None, Some("0;15")), light);
        assert_eq!(measured(None, Some("nonsense")), None);
        assert_eq!(measured(None, None), None, "dark is only assumed");
    }

    /// The style `slot` has under `look`, as the bytes a row opens with.
    fn opened(theme: &Theme, picked: bool, slot: Slot) -> String {
        show(Look::of(theme, picked, true));
        drawn(slot.tag())
    }

    #[test]
    fn a_slots_number_is_its_place_in_the_table() {
        // [`Slot::of`] reads a name by its number, and the table by its order.
        for (index, slot) in Slot::ALL.iter().enumerate() {
            assert_eq!(*slot as usize, index, "{slot:?}");
            assert_eq!(slot.tag(), format!("\u{1b}[38;9;{index}m"));
            assert_eq!(
                super::super::pacer::colour_at(slot.tag()),
                Some(slot.tag().len())
            );
        }
        assert_eq!(Slot::of("51"), None);
        assert_eq!(Slot::of("x"), None);
        let keys: Vec<&str> = Slot::ALL.iter().map(|slot| slot.key()).collect();
        let named = keys.iter().filter(|key| !key.is_empty()).count();
        // Forty colours -- `foreground` and `background` are the terminal's,
        // not a slot's -- and ten of code (`theme.zig:1140-1147@v0.0.21`).
        assert_eq!(named, 38 + 10);
        assert_eq!(Slot::ALL.iter().filter(|slot| slot.is_syntax()).count(), 10);
    }

    #[test]
    fn fxs_own_theme_is_upstreams_indices_in_both_modes() {
        // `fx_dark` and `fx_light`, `theme.zig:114-207@v0.0.21`, before the
        // zeros it tells equal slots apart by.
        let index = |n: u8| format!("\u{1b}[38;5;{n}m");
        let strong = |n: u8| format!("\u{1b}[1;38;5;{n}m");
        for (mode, of) in [(Mode::Dark, 0usize), (Mode::Light, 1)] {
            let theme = Theme::own(mode);
            for (slot, wanted) in [
                (Slot::Divider, [240, 250]),
                (Slot::Hint, [255, 235]),
                (Slot::Statusline, [245, 241]),
                (Slot::NoticeText, [250, 241]),
                (Slot::Dim, [245, 247]),
                (Slot::Warning, [252, 238]),
                (Slot::Accent, [252, 238]),
                (Slot::ToolStdout, [245, 245]),
                (Slot::ToolStderr, [252, 252]),
                (Slot::Link, [75, 25]),
                (Slot::Text, [250, 241]),
                (Slot::Comment, [245, 243]),
                (Slot::Function, [252, 238]),
                (Slot::Constant, [250, 241]),
                // A failure stays quiet, and a topic is a label that is not
                // bold.
                (Slot::Failure, [245, 247]),
                (Slot::Topic, [255, 235]),
            ] {
                assert_eq!(
                    opened(&theme, false, slot),
                    index(wanted[of]),
                    "{mode:?} {slot:?}"
                );
            }
            for slot in [Slot::Tag, Slot::Subtitle, Slot::NoticeLabel, Slot::Selected] {
                assert_eq!(
                    opened(&theme, false, slot),
                    strong([255, 235][of]),
                    "{mode:?} {slot:?}"
                );
            }
            // What it leaves out draws nothing, and neither does a diff's sign
            // until a theme is picked.
            for slot in [
                Slot::Heading,
                Slot::Rule,
                Slot::Type,
                Slot::Call,
                Slot::DiffAddedMarker,
            ] {
                assert_eq!(opened(&theme, false, slot), "", "{mode:?} {slot:?}");
            }
            assert_eq!(
                opened(&theme, true, Slot::DiffAddedMarker),
                "\u{1b}[38;2;48;164;108m"
            );
            assert_eq!(
                opened(&theme, true, Slot::DiffRemovedMarker),
                "\u{1b}[38;2;229;72;77m"
            );
        }
        assert_eq!(
            opened(&Theme::own(Mode::Dark), false, Slot::Bar),
            "\u{1b}[48;5;239m\u{1b}[38;5;255m"
        );
        assert_eq!(
            opened(&Theme::own(Mode::Light), false, Slot::Bar),
            "\u{1b}[48;5;251m\u{1b}[38;5;237m"
        );
    }

    #[test]
    fn off_is_the_terminals_own_colours_and_fills_every_slot() {
        // `offParams`, `theme.zig:216-243@v0.0.21`.
        let theme = Theme::off(Mode::Light);
        assert_eq!(theme.mode, Mode::Light);
        for (slot, wanted) in [
            (Slot::Hint, "\u{1b}[39m"),
            (Slot::Selected, "\u{1b}[1;39m"),
            (Slot::Dim, "\u{1b}[90m"),
            (Slot::Red, "\u{1b}[31m"),
            (Slot::DiffAddedWord, "\u{1b}[1;32m"),
            (Slot::Call, "\u{1b}[34m"),
            (Slot::Bar, "\u{1b}[7m"),
            (Slot::Failure, "\u{1b}[31m"),
        ] {
            assert_eq!(opened(&theme, true, slot), wanted, "{slot:?}");
        }
        for &slot in Slot::ALL {
            assert_ne!(opened(&theme, true, slot), "", "{slot:?}");
        }
    }

    /// A theme that gives `slot` this style over fx's own dark one.
    fn with(slot: Slot, style: Style) -> Theme {
        let mut theme = Theme::own(Mode::Dark);
        theme.set(slot, style);
        theme
    }

    #[test]
    fn what_closes_a_slot_closes_all_its_theme_opened_and_gives_back_what_was_under_it() {
        let red = Ink::Rgb(255, 0, 0);
        let loud = Style {
            bg: Some(Ink::Rgb(1, 2, 3)),
            italic: true,
            ..Style::strong(red)
        };
        show(Look::of(&with(Slot::Link, loud), true, true));
        let link = Slot::Link.tag();
        // In plain text.
        assert_eq!(
            drawn(&format!("{link}a\u{1b}[39mb")),
            "\u{1b}[48;2;1;2;3m\u{1b}[1;3;38;2;255;0;0ma\
             \u{1b}[39m\u{1b}[49m\u{1b}[22m\u{1b}[23mb"
        );
        // In bold text, whose bold is not the link's to end.
        let bold = drawn(&format!("\u{1b}[1mx{link}a\u{1b}[39mb\u{1b}[22mc"));
        assert!(
            bold.ends_with("\u{1b}[22m\u{1b}[23m\u{1b}[1mb\u{1b}[22mc"),
            "{bold:?}"
        );
        // An emphasis that ends inside it leaves its own on.
        assert!(drawn(&format!("{link}a\u{1b}[3mb\u{1b}[23mc")).ends_with("\u{1b}[23m\u{1b}[3mc"));
        // Another slot takes over without a close between them.
        let dim = Slot::Dim.tag();
        assert!(drawn(&format!("{link}a{dim}b"))
            .ends_with("a\u{1b}[49m\u{1b}[22m\u{1b}[23m\u{1b}[38;5;245mb"));
        // One the theme leaves out draws nothing, so what it stands in goes
        // on through its close.
        let none = Slot::Heading.tag();
        assert!(drawn(&format!("{link}a{none}b\u{1b}[39mc\u{1b}[39m"))
            .ends_with("abc\u{1b}[39m\u{1b}[49m\u{1b}[22m\u{1b}[23m"));
        // And a reset ends everything, once.
        assert!(drawn(&format!("{link}a\u{1b}[0mb\u{1b}[39m")).ends_with("a\u{1b}[0mb\u{1b}[39m"));
    }

    #[test]
    fn a_rules_colour_takes_the_place_of_its_dim_and_no_colour_leaves_it_dim() {
        // `mark(.dim)`, `ansi.zig:41-47@v0.0.21`.
        let row = format!("\u{1b}[2m{}--\u{1b}[39m\u{1b}[22m x", Slot::Rule.tag());
        show(Look::of(&Theme::own(Mode::Dark), false, true));
        assert_eq!(drawn(&row), "\u{1b}[2m--\u{1b}[22m x");
        show(Look::of(
            &with(Slot::Rule, Style::ink(Ink::Rgb(9, 9, 9))),
            true,
            true,
        ));
        assert_eq!(
            drawn(&row),
            "\u{1b}[2m\u{1b}[22m\u{1b}[38;2;9;9;9m--\u{1b}[39m\u{1b}[2m\u{1b}[22m x"
        );
    }

    #[test]
    fn without_colours_the_chosen_row_of_every_list_is_bold() {
        // fx v0.0.21 draws the `@` list's bar in two colours and nothing else,
        // so under `NO_COLOR` nobody can see what Enter takes.
        let plain = |theme: &Theme, row: &str| {
            let look = Look::of(theme, true, true);
            let (mut pen, mut out) = (Pen::default(), String::new());
            for piece in row.split_inclusive('m') {
                let at = piece.find('\u{1b}').unwrap_or(piece.len());
                out.push_str(&piece[..at]);
                if at < piece.len() {
                    pen.write_in(&piece[at..], false, &look, &mut out);
                }
            }
            out
        };
        // One that says its chosen row is not bold is overruled too.
        let thin = with(Slot::Selected, Style::ink(Ink::Rgb(1, 2, 3)));
        for theme in [Theme::own(Mode::Dark), Theme::off(Mode::Dark), thin] {
            for slot in [Slot::Bar, Slot::Selected, Slot::Tag] {
                let row = plain(&theme, &format!("{}row{RESET}", slot.tag()));
                assert!(
                    ["\u{1b}[1mrow\u{1b}[0m", "\u{1b}[1;7mrow\u{1b}[0m"].contains(&row.as_str()),
                    "{slot:?}: {row:?}"
                );
            }
            // The rows beside it are not.
            let row = plain(&theme, &format!("{}row{RESET}", Slot::Dim.tag()));
            assert_eq!(row, "row\u{1b}[0m");
        }
        // The letters an `@` query found end their own bold and not the row's.
        let bar = Slot::Bar.tag();
        assert_eq!(
            plain(
                &Theme::own(Mode::Dark),
                &format!("{bar}a\u{1b}[1mb\u{1b}[22mc{RESET}")
            ),
            "\u{1b}[1ma\u{1b}[1mb\u{1b}[22m\u{1b}[1mc\u{1b}[0m"
        );
    }

    #[test]
    fn without_truecolor_a_direct_colour_is_the_nearest_of_the_256() {
        // `rgbToAnsi256`, `theme.zig:797-815@v0.0.21`.
        for (rgb, index) in [
            ([255, 0, 0], 196),
            ([0, 0, 0], 16),
            ([255, 255, 255], 231),
            ([161, 161, 161], 247),
            ([10, 199, 180], 43),
            ([8, 8, 8], 232),
        ] {
            assert_eq!(nearest_indexed(rgb[0], rgb[1], rgb[2]), index, "{rgb:?}");
        }
        show(Look::of(
            &with(Slot::Dim, Style::ink(Ink::Rgb(161, 161, 161))),
            true,
            false,
        ));
        assert_eq!(drawn(Slot::Dim.tag()), "\u{1b}[38;5;247m");
    }

    #[test]
    fn a_failure_is_red_only_under_a_theme_that_sets_a_red() {
        // `failureStyle`, `render.zig:112-133@v0.0.21`.
        let red = Style::ink(Ink::Rgb(227, 70, 113));
        assert_eq!(
            opened(&with(Slot::Red, red), true, Slot::Failure),
            "\u{1b}[38;2;227;70;113m"
        );
        assert_eq!(
            opened(&Theme::own(Mode::Dark), true, Slot::Failure),
            "\u{1b}[38;5;245m"
        );
    }

    #[test]
    fn a_theme_can_draw_code_without_colours() {
        let mut theme = Theme::off(Mode::Dark);
        theme.highlight = false;
        for slot in [Slot::Keyword, Slot::Punctuation, Slot::Call] {
            assert_eq!(opened(&theme, true, slot), "", "{slot:?}");
        }
        assert_eq!(opened(&theme, true, Slot::InlineCode), "\u{1b}[36m");
    }
}
