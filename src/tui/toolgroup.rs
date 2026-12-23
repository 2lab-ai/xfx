//! The tool group: what the transcript shows for the calls a turn makes
//! between two pieces of its text (`vercel-labs/fx@v0.0.21
//! src/ui/transcript/tool_group_projection.zig`).
//!
//! ```text
//! ● Edited a file, ran commands, read files ✗
//! ├ Read a.txt, b.txt
//! ├ Couldn't read missing.txt
//! ├ Ran sleep, echo
//! ├ Exited 3 echo · two
//! └ Edited a.txt +1/-1
//! ```
//!
//! The header says what the calls did, with no counts: edits first, then the
//! kind of work there was most of, and at most three kinds
//! ([`Tally::header`]). A row stands for every call that did the same thing --
//! each file read, each edit of one file, a command run again -- and says how
//! the latest of them stands ([`rows`]). A group of one row is that row alone.
//!
//! **A row is made out of facts and never out of another row's words.** What a
//! call did comes with it ([`Shown`], [`Outcome`], its reason), so a session
//! read back from its log makes the rows the live one had.
//!
//! **The rows are rebuilt whole on every change**, because a call can change
//! an earlier row and the header above it. So the group is a block the
//! transcript can rewrite while it is open
//! (`super::transcript::Transcript::queue_block`), not lines appended one by
//! one, and it is laid out at the screen's width: how many names a row has
//! room for depends on it.
//!
//! **While the group is open the model may still add a call to it**
//! ([`ToolGroup::close`]). Until then a command that ended still reads as
//! running, no `✓` shows, and a call with a row of its own keeps it:
//! otherwise the mark would go away again with the next call, and a line would
//! vanish from under the person reading it. Once it closes, the group is what
//! a resumed session makes of the same calls.
//!
//! **A theme switch draws the rows again**, open block or closed: each header
//! and call row is handed to the transcript with how it is drawn in either
//! mode ([`Block`]), and a report puts that drawing back on the row rather
//! than recolouring it.
//!
//! Nothing a call printed is shown here but the one line that says why it
//! failed (`crate::tools::row::reason`).

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::markdown::code_highlight::{self, Variant};
use crate::markdown::{code_highlight_languages, theme as syntax};
use crate::mcp::words::{self, Stand};
use crate::tools::row::About;
use crate::tools::short_command::{self, Named, Steps};
use crate::tools::{
    mcp, mutate, read, skill, terminal, Activity, LineChanges, Outcome, Presentation, Shown,
};

use super::hyperlink;
use super::theme::{DocumentRow, Mode, Palette, Redraw, CANCELLED_MARK};
use super::wrap;

/// What a stopped group's own line asks, after what was stopped
/// (`cancellation_follow_up`), in this product's name.
const CANCELLED_FOLLOW_UP: &str = " \u{b7} What can xfx do differently?";

/// How many kinds of work a header names before `, and more`.
const HEADER_KINDS: usize = 3;

/// The fewest cells a failed row gives its reason. With less room it leaves
/// the reason out: Ctrl-O shows the whole result.
const REASON_CELLS: usize = 8;

/// How much of a command fx reads to make its row
/// (`max_run_command_activity_source_bytes`, `vercel-labs/fx@481104fd
/// src/core/tooling/tool_presentation.zig:22`).
const COMMAND_SOURCE_BYTES: usize = 120 * 120;

/// How many bytes of a command's row a call keeps, spelled: the bound fx
/// stores a command's row at so the transcript can cut it at the live width
/// (`max_run_command_reflow_bytes`, `:23`, less the byte
/// `formatRunCommandDetailBounded` keeps for its own check, `:441`).
///
/// Not the row's width: the row is cut at the screen's, with an ellipsis, when
/// it is written (`super::transcript`'s `ellipsized`), and Ctrl-O wraps it. The
/// bound keeps a four-megabyte command from being copied into every rebuild of
/// the block.
const COMMAND_TARGET_BYTES: usize = COMMAND_SOURCE_BYTES - 1;

/// How many bytes of a command fx's status phrase keeps, spelled: the phrase
/// the call's row is made from before the transcript puts the stored command
/// in its place (`max_run_command_activity_bytes`, `tool_presentation.zig:21`;
/// `formatRunCommandActivity`, `:393-416`), and the one Ctrl-O looks in for an
/// argument the heading already shows ([`status`]).
const COMMAND_STATUS_BYTES: usize = 120;

/// How many bytes of a file change's path a row keeps, spelled: fx's bound
/// for it (`diff.max_encoded_label_bytes`, `src/core/output/diff.zig:10@481104fd`,
/// `fileMutationDisplayPath`), for `write_file` and `edit_file` alone
/// (`file_mutation_contract.isToolName`,
/// `src/core/tooling/file_mutation_contract.zig:487-490`).
const TARGET_BYTES: usize = 4 * 1024;

/// How many bytes of a failure's reason a row keeps, spelled
/// (`failureStatusDetail`, `src/core/agent/runtime/tool_presentation.zig:
/// 1445-1493@481104fd`).
const REASON_BYTES: usize = 256;

/// What a row's argument or reason ends with when its bound cut it
/// (`encodeTerminalSafe`'s marker, `text_utils.zig:358@481104fd`).
const CUT: &str = "...";

/// How many columns of a call's argument the transcript's own row keeps: one
/// more than the widest screen there is (a screen's width is a `u16`), so the
/// row is still wider than any screen and is cut there with its ellipsis,
/// cell for cell what the whole argument would show (`super::transcript`'s
/// `ellipsized`). Ctrl-O's heading keeps the whole argument, as fx's expanded
/// row is never clipped (`formatExpandedChild`,
/// `tool_group_projection.zig:786-787@481104fd`).
///
/// A read's, a list's or a pattern's argument is the model's at any length,
/// up to the stream's 8 MiB (`crate::gateway::sse::MAX_COMPLETION_BYTES`) and
/// four times that spelled, and the group's block is drawn again whole, in
/// both modes, on every change: kept whole, a redraw took 0.46 s for 8 MiB of
/// `a` and 1.8 s for 4 Mi U+009B, the session 1.25 GiB at its peak
/// (`.prd/tui-phase5/receipts/cancel-marker/round2/`).
///
/// Columns and nothing else: a bound on bytes cut text a screen shows -- a
/// letter under 196 608 combining marks lost the `tail` after it (round 3).
/// A cluster that holds many bytes is kept whole, as the screen keeps it
/// (`super::grid::tokenize_row` joins every mark to its cell), and what it
/// costs a redraw is paid once ([`Call::inline`], and the transcript's own
/// cache of the rows it writes).
const INLINE_CELLS: usize = u16::MAX as usize + 1;

/// `target`, spelled as [`spelled`] spells an argument that is not a command,
/// as the transcript's own row keeps it: whole when it is no wider than
/// [`INLINE_CELLS`], and otherwise up to the last whole unit that fits, ended
/// [`CUT`].
///
/// A unit is one of `target`'s grapheme clusters, or a spelling it already
/// holds (`\xNN`, `\u{N}`, [`spelling_at`]) with whatever joins its last
/// character, so the cut never falls inside a spelling, and inside a cluster
/// only before a spelling's `\` that a Prepend character took in (UAX #29
/// GB9b, [`unit_at`]). That is past 65 536 columns, in a cell no screen
/// shows: a screen of up to 65 534 columns cuts the kept row and the whole
/// at the same cell and draws them the same (the equality test, at 40, 120,
/// 1000 and 65 534 columns).
///
/// **`target` is the channel's, spelled** wherever a session gives one
/// (`super::bridge`'s `made_inert`, a turn's calls and a resumed session's),
/// and spelling it again changes nothing: its units are the spelled text's
/// clusters, so a ZWJ family spelled in pieces may be cut between them. Raw
/// text, which only the row's own spelling tests give it (so no assertion),
/// is cut between raw clusters; a raw cluster spelled wider than `u16::MAX`
/// cells is measured at that (`super::wrap::width` saturates), kept whole.
fn inline(target: &str) -> String {
    let mut out = String::new();
    let mut cells = 0usize;
    let mut rest = target;
    while !rest.is_empty() {
        let unit = &rest[..unit_at(rest)];
        let unit_spelled = spelled_whole(unit);
        cells += usize::from(super::wrap::width(&unit_spelled));
        if cells > INLINE_CELLS {
            out.push_str(CUT);
            return out;
        }
        out.push_str(&unit_spelled);
        rest = &rest[unit.len()..];
    }
    out
}

/// How many bytes of `rest` its first unit takes ([`inline`]): a spelling and
/// what joins its last character, or one grapheme cluster -- ended before a
/// spelling it took in.
///
/// A character UAX #29 calls Prepend (GB9b: U+0600-0605, U+06DD, U+070F,
/// ...) joins the character after it, a spelling's `\` too, and no spelling
/// names one: so a cluster that took in a `\` starting a spelling ends
/// before it, and the spelling is the next unit.
fn unit_at(rest: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    let cluster = |text: &str| text.graphemes(true).next().map_or(text.len(), str::len);
    match spelling_at(rest) {
        // Its last character is `}` or a hex digit, and a mark after it joins
        // it, so the cluster that character starts is the spelling's end.
        Some(len) => len - 1 + cluster(&rest[len - 1..]),
        // `rest` starts with no spelling, so a `\` that starts one is past
        // the cluster's first character and the unit is never empty.
        None => {
            let whole = cluster(rest);
            rest[..whole]
                .char_indices()
                .find(|&(at, character)| character == '\\' && spelling_at(&rest[at..]).is_some())
                .map_or(whole, |(at, _)| at)
        }
    }
}

/// The length of the spelling `rest` starts with, if it starts with one:
/// `\xNN` or `\u{N}`, one to six hex digits, as [`Spelling`] writes them
/// (`crate::tools::question::terminal_safe`). Text the model wrote that reads
/// the same is taken for one too, which only keeps a cut from falling inside
/// it.
fn spelling_at(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'\\') {
        return None;
    }
    match bytes.get(1) {
        Some(b'x')
            if bytes
                .get(2..4)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) =>
        {
            Some(4)
        }
        Some(b'u') if bytes.get(2) == Some(&b'{') => {
            let digits = bytes[3..]
                .iter()
                .take(7)
                .take_while(|byte| byte.is_ascii_hexdigit())
                .count();
            ((1..=6).contains(&digits) && bytes.get(3 + digits) == Some(&b'}'))
                .then_some(4 + digits)
        }
        _ => None,
    }
}

/// What a call does, for the row it goes on and for the header. Told by the
/// tool's own presentation, which is one constant a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Skill,
    /// A file of a skill's, by its own words (`Read skill resource`).
    SkillFile,
    Glob,
    Grep,
    List,
    Write,
    Edit,
    Folder,
    Command,
    Mcp,
    /// A search for skills and tools.
    Find,
    /// The definition of an MCP tool.
    Load,
}

impl Kind {
    fn of(presentation: Presentation) -> Self {
        let is = |spec: &crate::tools::ToolSpec| spec.presentation() == presentation;
        match presentation.activity {
            _ if presentation == mcp::DYNAMIC => Self::Mcp,
            Activity::Command => Self::Command,
            Activity::Edit => Self::Edit,
            Activity::Write if is(&mutate::CREATE_FOLDER) => Self::Folder,
            Activity::Write => Self::Write,
            Activity::List if is(&read::GLOB_FILES) => Self::Glob,
            Activity::List => Self::List,
            _ if is(&read::GREP_FILES) => Self::Grep,
            _ if is(&skill::SKILL) => Self::Skill,
            _ if presentation == skill::RESOURCE_PRESENTATION => Self::SkillFile,
            _ if is(&mcp::CAPABILITY_SEARCH) => Self::Find,
            _ if is(&mcp::MCP_SELECT_TOOL) => Self::Load,
            _ => Self::Read,
        }
    }

    /// Whether this is a change of one file, whose lines are counted.
    fn changes_a_file(self) -> bool {
        matches!(self, Self::Write | Self::Edit)
    }

    /// What a call of this kind failed to do: `Couldn't read`.
    fn verb(self) -> &'static str {
        match self {
            Self::Read | Self::SkillFile => "read",
            Self::Glob => "match",
            Self::Grep | Self::Find => "search",
            Self::List => "list",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Folder => "create",
            Self::Command => "run",
            Self::Mcp => "use",
            Self::Skill | Self::Load => "load",
        }
    }
}

/// Commands coloured once, by their text and whether the screen is dark.
type Colours = RefCell<HashMap<(String, bool), String>>;

/// The calls of one group, in the order they started.
#[derive(Debug, Clone, Default)]
pub(crate) struct ToolGroup {
    calls: Vec<Call>,
    /// The rows last handed to the transcript, or empty while the group has no
    /// block on the screen. A rebuild that comes out the same is not queued
    /// again.
    drawn: Vec<String>,
    /// Whether the block is its header alone: `/settings`' `Collapse tool
    /// calls`, as the shell last set it ([`Self::set_collapsed`]).
    collapsed: bool,
    /// The columns the rows are laid out for ([`Self::set_cols`]); 0 before
    /// the shell has said.
    cols: u16,
    stage: Stage,
    /// Whether its turn is known to make no call after its last
    /// ([`Self::ends_its_turn`]).
    last_of_turn: bool,
    /// Whether a file change waits for an answer on the screen: its review
    /// says what the change is, so the group does not say it too.
    reviewing: bool,
    /// Each command as the highlighter coloured it, by its text and mode.
    /// The block is drawn again whole on every change, in both modes, and the
    /// colouring depends on nothing else.
    colours: Colours,
}

/// Whether the model may still add a call to a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Open,
    /// It wrote, asked or was told something.
    MovedOn,
    /// Its turn ended, and no call came after the group's last.
    TurnOver,
}

#[derive(Debug, Clone)]
struct Call {
    id: String,
    shown: Shown,
    kind: Kind,
    /// Its argument as a row names it ([`Call::name`]), made once: an
    /// argument can be megabytes and a row is rebuilt on every change.
    name: OnceCell<String>,
    state: State,
    /// Why it failed, in a few words (`crate::tools::row::reason`).
    reason: Option<String>,
    /// The file it read or changed, as the tool resolved it.
    file: Option<String>,
    /// Whether the open group has drawn a row this call began.
    own_row: bool,
}

/// Where a call has got to, as its row says it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// The model has written it, or is writing it, and it has not begun.
    Pending,
    Running,
    /// It did what it was asked; a file change carries what it changed.
    Done(Option<LineChanges>),
    /// A file change that changed nothing.
    Unchanged,
    /// It refused on its own.
    Failed,
    /// A command that ran to this status. Zero is a success.
    Exited(i32),
    Signalled(i32),
    /// The call has come back and its command has not ended.
    StillRunning,
    TimedOut,
    Denied,
    Cancelled,
}

impl State {
    /// It did what it was asked.
    fn completed(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Unchanged | Self::Exited(0))
    }

    /// It was tried and went wrong. A refusal and a stop are not failures.
    fn failed(&self) -> bool {
        match self {
            Self::Failed | Self::Signalled(_) | Self::TimedOut => true,
            Self::Exited(code) => *code != 0,
            _ => false,
        }
    }

    fn settled(&self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }

    fn stand(&self) -> Stand {
        match self {
            Self::Pending => Stand::Preparing,
            Self::Running => Stand::Running,
            Self::Denied => Stand::Denied,
            Self::Cancelled => Stand::Cancelled,
            state if state.failed() => Stand::Failed,
            _ => Stand::Done,
        }
    }
}

/// One change of [`ToolGroup`], as [`ToolGroup::finish`] is told it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Finished {
    pub(crate) ok: bool,
    pub(crate) outcome: Outcome,
    pub(crate) changes: Option<LineChanges>,
    pub(crate) reason: Option<String>,
    pub(crate) file: Option<String>,
}

/// A group's block, one entry per row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Block {
    pub(crate) rows: Vec<String>,
    /// What each row is, for a theme report that later repaints it.
    pub(crate) kinds: Vec<DocumentRow>,
    /// How each row is drawn in either mode, for the rows a report draws again.
    pub(crate) redraws: Vec<Option<Redraw>>,
}

impl Call {
    fn new(id: String, shown: Shown, state: State) -> Self {
        Self {
            id,
            kind: Kind::of(shown.presentation),
            shown,
            name: OnceCell::new(),
            state,
            reason: None,
            file: None,
            own_row: false,
        }
    }

    /// The call's argument as the model gave it.
    fn target(&self) -> Option<&str> {
        self.shown.target.as_deref()
    }

    /// What its row names it by: a file by its own name, a command by its
    /// whole text, anything else by its argument.
    fn name(&self) -> &str {
        self.name.get_or_init(|| {
            let default = self.shown.presentation.default_target;
            match (self.kind, self.target()) {
                // The blanks after it are no part of it, nor of its length.
                (Kind::Command, Some(command)) => {
                    let command = command.trim_end_matches([' ', '\t', '\r', '\n']);
                    spelled(command, self.shown.presentation)
                }
                (Kind::Read | Kind::Write | Kind::Edit, Some(path)) => inline(base_name(path)),
                (Kind::Find, Some(query)) => format!("{default} for {}", inline(query)),
                (_, Some(target)) => inline(target),
                (_, None) => default.to_string(),
            }
        })
    }

    /// Whether a shell command was refused by the tool before it ran: the
    /// model's own mistake, and no command that failed.
    fn never_ran(&self) -> bool {
        self.kind == Kind::Command && self.state == State::Failed
    }

    fn command_failed(&self) -> bool {
        self.kind == Kind::Command && self.state.failed() && !self.never_ran()
    }

    fn steps(&self) -> Option<&Steps> {
        match &self.shown.about {
            About::Command { steps, .. } => Some(steps),
            _ => None,
        }
    }

    /// The words for the MCP tool it calls or loads.
    fn mcp_words(&self) -> &str {
        match &self.shown.about {
            About::Mcp(words) => words,
            _ => self.name(),
        }
    }

    /// Why it failed, as a row quotes it: a server's words by the wider rule
    /// every text of a server's is written by.
    fn why(&self) -> Option<String> {
        let reason = self.reason.as_deref()?;
        let spelled = match self.kind {
            Kind::Mcp => server_spelled(reason),
            _ => flattened(reason),
        };
        (!spelled.is_empty()).then_some(spelled)
    }

    /// The file a change changed: as the tool resolved it, and before that the
    /// path the call named.
    fn changed_file(&self) -> Option<Cow<'_, str>> {
        match &self.file {
            Some(file) => Some(file.into()),
            None => self.target().map(normalized),
        }
    }

    /// Whether it is about a command an earlier call started: it waits for one
    /// or stops one, and runs none.
    fn follows_up(&self) -> bool {
        self.kind == Kind::Command && self.shown.presentation != terminal::TERMINAL.presentation()
    }

    /// Whether it looks whether a command has ended.
    fn checks(&self) -> bool {
        self.follows_up() && self.shown.presentation.running == "Waiting for"
    }

    fn command_key(&self) -> Option<u64> {
        match &self.shown.about {
            About::Command { key, .. } => Some(*key),
            _ => None,
        }
    }

    /// What it was asked to do, for telling a second try from other work.
    fn retry_key(&self) -> Option<String> {
        let target = match (&self.shown.about, self.kind) {
            // An MCP tool's next call may do other work.
            (_, Kind::Mcp) => return None,
            (About::Command { steps, .. }, _) => steps
                .short("")
                .map_or_else(|| self.name().to_string(), |named| named.steps.join(",")),
            (About::Folder(folder), _) => folder.clone(),
            _ => self.target()?.to_string(),
        };
        Some(format!("{:?}\u{0}{target}", self.kind))
    }
}

/// A path's last part, or all of a path that ends in none.
fn base_name(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit('/').next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

/// A path without its `.` parts and its doubled or trailing slashes, so
/// `./src//main.rs` and `src/main.rs` are one file. `..` stays: a symlinked
/// folder can make it name another file.
fn normalized(path: &str) -> Cow<'_, str> {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let joined = parts.join("/");
    let whole = if path.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    };
    if whole == path {
        path.into()
    } else {
        whole.into()
    }
}

/// The failed calls of a group that a later one made good.
#[derive(Default)]
struct Retries {
    /// The calls a retry stands for now.
    fixed: HashSet<usize>,
    /// Which try a call was that completed after such failures.
    tries: HashMap<usize, usize>,
    /// The failed changes of a file that a later change of it made good. They
    /// count on that file's row.
    folded: HashMap<usize, String>,
}

impl Retries {
    fn of(calls: &[Call], open: bool) -> Self {
        let mut found = Self::default();
        let mut run: Vec<usize> = Vec::new();
        let mut run_key = String::new();
        let mut failed_changes: Vec<(usize, String)> = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            // A failure somebody can see keeps its row while the group is
            // open.
            if open && call.own_row && call.state.failed() {
                run.clear();
                continue;
            }
            if call.kind.changes_a_file() {
                // The next edit of a file can be another change than the one
                // that failed, so it is not fixed by it, only counted.
                run.clear();
                let Some(path) = call.target().map(normalized) else {
                    continue;
                };
                if call.state.failed() {
                    failed_changes.push((index, path.into_owned()));
                } else if call.state.completed() {
                    failed_changes.retain(|(failed, named)| {
                        let same = *named == path;
                        if same {
                            found.folded.insert(*failed, named.clone());
                        }
                        !same
                    });
                }
                continue;
            }
            let Some(key) = call.retry_key() else {
                run.clear();
                continue;
            };
            if key != run_key {
                run.clear();
            }
            // A command that never ran is replaced by the next try as soon as
            // there is one. One that ran and failed stays: its row says
            // `passed on the 3rd run`.
            let runs = call.kind == Kind::Command && !call.never_ran();
            if let Some(last) = run.last().filter(|_| {
                call.never_ran() || (call.kind == Kind::Command && call.state == State::Running)
            }) {
                found.fixed.insert(*last);
            }
            if call.state.failed() && !runs {
                run.push(index);
                run_key = key;
                continue;
            }
            if call.state.completed() && !run.is_empty() {
                found.tries.insert(index, run.len() + 1);
                found.fixed.extend(run.iter().copied());
            }
            run.clear();
        }
        found
    }

    fn gone(&self, index: usize) -> bool {
        self.fixed.contains(&index) || self.folded.contains_key(&index)
    }
}

/// What the calls of one row have in common.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Same<'a> {
    /// Nothing: the call keeps a row of its own.
    Alone,
    /// The same command, one call after the other.
    Command(u64),
    /// Commands one after the other that ran: one row names their steps.
    Commands,
    /// Every call about one command that runs, by that command.
    Session(u64),
    /// Every file read, wherever it is in the group.
    Read,
    Skill,
    /// Every search with one tool.
    Search(Kind),
    /// Every change of one file, and the path this call named it by.
    Change {
        file: Cow<'a, str>,
        named: Cow<'a, str>,
    },
    /// Every call of one MCP tool.
    Mcp(&'a str),
}

impl<'a> Same<'a> {
    fn of(call: &'a Call) -> Self {
        // One that failed, was refused or was stopped keeps its own row, so
        // what happened to it shows. A command's failed runs still join: its
        // row says it passed after them.
        let ran_wrong =
            call.state.failed() || matches!(call.state, State::Denied | State::Cancelled);
        match call.kind {
            Kind::Command => match &call.shown.about {
                About::Command { key, .. }
                    if !call.never_ran()
                        && !matches!(call.state, State::Denied | State::Cancelled) =>
                {
                    if call.follows_up() {
                        Self::Session(*key)
                    } else {
                        Self::Command(*key)
                    }
                }
                _ => Self::Alone,
            },
            _ if ran_wrong || call.target().is_none() => Self::Alone,
            Kind::Read => Self::Read,
            Kind::Skill => Self::Skill,
            Kind::Glob | Kind::Grep => Self::Search(call.kind),
            Kind::Write | Kind::Edit => {
                let named = call.target().map(normalized).unwrap_or_default();
                Self::Change {
                    file: call.changed_file().unwrap_or_else(|| named.clone()),
                    named,
                }
            }
            Kind::Mcp => Self::Mcp(call.target().unwrap_or_default()),
            _ => Self::Alone,
        }
    }

    fn joins(&self, row: &Row<'a>) -> bool {
        #[cfg(test)]
        ROWS_ASKED.with(|asked| asked.set(asked.get() + 1));
        match (self, &row.same) {
            (Self::Alone | Self::Commands, _) => false,
            (Self::Change { file, named }, Self::Change { file: other, .. }) => {
                // One still running has only the path it named.
                file == other || row.named.iter().any(|name| name == named)
            }
            (Self::Session(key), same) => *same == Self::Session(*key) || row.session == Some(*key),
            (one, other) => one == other,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many times a row was asked whether a call is one of its own.
    static ROWS_ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The rows of changed files, by the file and by each path a change named it
/// by, so that a call finds the row [`Same::joins`] would without asking every
/// one: a turn can change hundreds of files, and each of its events lays the
/// group out again.
#[derive(Default)]
struct Changed<'a> {
    files: HashMap<Cow<'a, str>, usize>,
    named: HashMap<Cow<'a, str>, usize>,
}

impl<'a> Changed<'a> {
    fn row(&self, file: &str, named: &str) -> Option<usize> {
        let (file, named) = (self.files.get(file), self.named.get(named));
        file.into_iter().chain(named).min().copied()
    }

    /// The row a change of `file` that names it `named` is put on, if there is
    /// one: `next` is the one it begins otherwise.
    fn put(&mut self, file: &Cow<'a, str>, named: &Cow<'a, str>, next: usize) -> Option<usize> {
        let at = self.row(file, named);
        if at.is_none() {
            self.files.insert(file.clone(), next);
        }
        // A path can name two rows' files, and the first of them has it.
        let on = at.unwrap_or(next);
        let first = self.named.entry(named.clone()).or_insert(on);
        *first = on.min(*first);
        at
    }
}

/// One row: the calls that share it, and the one whose state it says.
struct Row<'a> {
    call: &'a Call,
    /// Where that call is in the group.
    index: usize,
    /// Where the call that began the row is.
    began: usize,
    same: Same<'a>,
    calls: usize,
    /// Calls of it the model is still writing.
    preparing: usize,
    failures: usize,
    /// The files, skills or patterns it names, each once, the latest last.
    names: Vec<&'a Call>,
    /// The folders a search looked in, each once.
    folders: Vec<&'a str>,
    /// The commands of a [`Same::Commands`] row.
    commands: Vec<&'a Call>,
    /// The command of it that goes on after its call.
    goes_on: Option<u64>,
    /// The command of it that later calls are about.
    session: Option<u64>,
    /// The lines its changes add up to.
    changes: LineChanges,
    writes: usize,
    failed_changes: usize,
    /// The paths its changes named the file by.
    named: Vec<Cow<'a, str>>,
    /// The file its latest completed change wrote.
    file: Option<&'a str>,
    /// Which try its latest call was, when that completed after failing.
    tries: usize,
    /// The calls of later rows that said the same.
    repeats: usize,
    /// What the completed command said that a pending one is written over.
    covered: Option<String>,
    /// The turn ended on its latest call, which failed.
    ends_turn: bool,
    /// Its group's last row, while the model may still add to it.
    open: bool,
    /// Its turn has ended.
    turn_over: bool,
}

impl<'a> Row<'a> {
    fn new(call: &'a Call, index: usize, same: Same<'a>) -> Self {
        Self {
            call,
            index,
            began: index,
            same,
            calls: 0,
            preparing: 0,
            failures: 0,
            names: Vec::new(),
            folders: Vec::new(),
            commands: Vec::new(),
            goes_on: None,
            session: None,
            changes: LineChanges::default(),
            writes: 0,
            failed_changes: 0,
            named: Vec::new(),
            file: None,
            tries: 0,
            repeats: 0,
            covered: None,
            ends_turn: false,
            open: false,
            turn_over: false,
        }
    }

    fn lists_names(&self) -> bool {
        self.names.len() > 1
    }

    fn all_calls(&self) -> usize {
        self.calls + self.repeats
    }

    /// Shows `calls` more that the model is still writing, the last of them
    /// `call`.
    fn prepare(&mut self, call: &'a Call, index: usize, calls: usize) {
        self.call = call;
        self.index = index;
        self.calls += calls;
        self.preparing += calls;
    }

    /// Whether `call` is one more step of this row of commands. Nothing that
    /// failed is, so a failure and its reason stay on a row of their own, and
    /// neither is anything after a command run twice.
    fn takes_step(&self, call: &Call) -> bool {
        let single = matches!(self.same, Same::Command(_)) && self.calls == 1 && self.failures == 0;
        let running = matches!(call.state, State::Running | State::StillRunning);
        (self.same == Same::Commands || single)
            && match self.call.state {
                // The row says how its latest call stands, so one that has
                // ended would say it of the command that goes on.
                State::Running | State::StillRunning => running,
                _ => self.call.state.completed() && (running || call.state.completed()),
            }
    }

    /// Puts `call` on the row.
    fn add(&mut self, call: &'a Call, index: usize, tries: usize) {
        self.calls += 1;
        self.preparing += usize::from(call.state == State::Pending);
        self.failures += usize::from(call.command_failed());
        if call.state == State::StillRunning && !call.follows_up() {
            self.goes_on = call.command_key();
        }
        // One that finishes first does not hide a change that still runs.
        let unfinished = matches!(self.same, Same::Change { .. } | Same::Skill)
            && !self.call.state.settled()
            && call.state.settled();
        if !unfinished {
            self.call = call;
            self.index = index;
        }
        self.tries = tries;
        match &self.same {
            Same::Read | Same::Skill | Same::Search(_) => {
                self.names.retain(|known| known.target() != call.target());
                self.names.push(call);
            }
            Same::Change { .. } => {
                if let State::Done(Some(changes)) = &call.state {
                    self.changes.added = self.changes.added.saturating_add(changes.added);
                    self.changes.removed = self.changes.removed.saturating_add(changes.removed);
                }
                self.writes += usize::from(call.kind == Kind::Write);
                let named = call.target().map(normalized).unwrap_or_default();
                if !self.named.contains(&named) {
                    self.named.push(named);
                }
                self.file = call.file.as_deref().or(self.file);
            }
            _ => {}
        }
        if matches!(self.same, Same::Search(_)) {
            let folder = match &call.shown.about {
                About::Folder(folder) if folder.trim_end_matches('/').is_empty() => "/",
                About::Folder(folder) => folder.trim_end_matches('/'),
                _ => "",
            };
            self.folders.retain(|known| *known != folder);
            self.folders.push(folder);
        }
    }
}

/// The rows of a group after the calls that do one thing share one. Each
/// keeps the place of its first call and shows its latest.
fn rows<'a>(calls: &'a [Call], retries: &Retries, open: bool, reviewing: bool) -> Vec<Row<'a>> {
    let mut rows: Vec<Row<'a>> = Vec::new();
    let mut changed = Changed::default();
    for (index, call) in calls.iter().enumerate() {
        if retries.gone(index) || hidden(call, reviewing) {
            continue;
        }
        let same = Same::of(call);
        // A command somebody has not seen yet waits on the row it will most
        // likely end on, so no row comes and goes.
        if call.state == State::Pending && call.kind == Kind::Command && !(open && call.own_row) {
            if let Some(at) = waits_on(&rows, &same) {
                let row = &mut rows[at];
                // It does not cover a command that runs or one that failed:
                // the header counts it.
                if !row.call.state.failed() && row.call.state != State::Running {
                    if row.preparing == 0 {
                        row.covered = repeat_key(row, open);
                    }
                    row.prepare(call, index, 1);
                }
                continue;
            }
        }
        let tries = retries.tries.get(&index).copied().unwrap_or(0);
        let joined = match &same {
            Same::Change { file, named } => changed.put(file, named, rows.len()),
            Same::Command(_) => rows
                .len()
                .checked_sub(1)
                .filter(|at| same.joins(&rows[*at])),
            _ => rows.iter().position(|row| same.joins(row)),
        };
        if let Some(at) = joined {
            rows[at].add(call, index, tries);
            continue;
        }
        // The first call about a command that goes on joins the row of the call
        // that started it.
        if let Same::Session(key) = same {
            let started = rows
                .iter()
                .rposition(|row| row.goes_on == Some(key) && row.session.is_none());
            if let Some(at) = started {
                let row = &mut rows[at];
                row.session = Some(key);
                if row.same == Same::Commands {
                    // The command it is about is the newest step it ran.
                    row.commands.push(call);
                }
                row.add(call, index, tries);
                continue;
            }
        }
        let runs = matches!(same, Same::Command(_)) && call.state != State::Pending;
        if let Some(last) = rows.last_mut().filter(|last| runs && last.takes_step(call)) {
            if last.same != Same::Commands {
                last.same = Same::Commands;
                last.commands.push(last.call);
            }
            last.commands.push(call);
            if call.state == State::StillRunning {
                last.goes_on = call.command_key();
            }
            last.calls += 1;
            last.call = call;
            last.index = index;
            continue;
        }
        let mut row = Row::new(call, index, same);
        row.add(call, index, tries);
        rows.push(row);
    }
    for path in retries.folded.values() {
        if let Some(row) = rows
            .iter_mut()
            .find(|row| row.named.iter().any(|named| named == path))
        {
            row.failed_changes += 1;
        }
    }
    join_repeats(rows, open)
}

/// Whether a call has no row and is not counted: a change while its review is
/// on the screen.
fn hidden(call: &Call, reviewing: bool) -> bool {
    reviewing && call.kind.changes_a_file() && !call.state.settled()
}

/// The row a command that has not begun waits on.
fn waits_on<'a>(rows: &[Row<'a>], same: &Same<'a>) -> Option<usize> {
    let last = rows.last()?;
    if matches!(same, Same::Session(_)) {
        return rows.iter().position(|row| same.joins(row));
    }
    let again = rows.iter().position(|row| {
        matches!(same, Same::Command(_)) && row.same == *same && !row.call.state.failed()
    });
    if again.is_some() {
        return again;
    }
    let commands = matches!(last.same, Same::Command(_) | Same::Commands);
    // One that failed is waited on by its own next run alone.
    let joins = last.call.kind == Kind::Command
        && (commands || last.call.state == State::Pending)
        && (!last.call.state.failed() || same.joins(last));
    joins.then(|| rows.len() - 1)
}

/// Folds a row that says what an earlier one says into it. While the group is
/// open a row somebody has seen keeps its place.
fn join_repeats<'a>(rows: Vec<Row<'a>>, open: bool) -> Vec<Row<'a>> {
    let mut kept: Vec<Row<'a>> = Vec::with_capacity(rows.len());
    let mut first: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let stays = open && row.call.own_row;
        if !stays {
            if let Some(at) = prepares_again(&row, &kept, &first) {
                let earlier = &mut kept[at];
                if earlier.call.state.completed() {
                    earlier.prepare(row.call, row.index, row.calls);
                }
                continue;
            }
        }
        if let Some(key) = repeat_key(&row, open) {
            match first.get(&key).copied().filter(|_| !stays) {
                Some(at) => {
                    let earlier = &mut kept[at];
                    if row.call.state.settled() {
                        earlier.repeats += row.calls;
                    } else {
                        let (began, calls) = (earlier.began, earlier.all_calls());
                        *earlier = Row {
                            began,
                            repeats: calls,
                            ..row
                        };
                    }
                    continue;
                }
                None => {
                    first.entry(key).or_insert(kept.len());
                }
            }
        }
        kept.push(row);
    }
    kept
}

/// The earlier row that said the command `row`'s call is about to run again.
fn prepares_again(
    row: &Row<'_>,
    kept: &[Row<'_>],
    first: &HashMap<String, usize>,
) -> Option<usize> {
    if row.preparing == 0 || row.preparing != row.calls || row.call.kind != Kind::Command {
        return None;
    }
    if row.call.target().is_some() {
        let steps = row.call.steps()?.short(row.call.name());
        let command = steps.map_or_else(
            || row.call.name().to_string(),
            |named| Paint::PLAIN.steps(&named),
        );
        return first.get(&format!("Ran {command}")).copied();
    }
    // Until there is a command the latest row of commands says one comes.
    kept.iter().rposition(|earlier| {
        matches!(earlier.same, Same::Command(_) | Same::Commands)
            && earlier.failures == 0
            && !earlier.call.state.failed()
    })
}

/// What a row says once it is done, for finding the one that said it first.
/// `None` for a row that keeps its place: one that lists names, one that
/// failed or was tried again, one that is not done.
fn repeat_key(row: &Row<'_>, open: bool) -> Option<String> {
    if row.preparing > 0 && row.call.kind == Kind::Command {
        return row.covered.clone();
    }
    let named = row.call.target().is_some();
    let mine = match row.same {
        Same::Commands => !(open && row.call.own_row),
        Same::Command(_) | Same::Mcp(_) => true,
        Same::Alone => named && !matches!(row.call.kind, Kind::Command | Kind::Write | Kind::Edit),
        _ => false,
    };
    if !mine
        || row.session.is_some()
        || row.failures > 0
        || row.tries > 1
        || row.call.state.failed()
    {
        return None;
    }
    let said = row.text(&Paint::PLAIN, u16::MAX).body;
    match row.call.state {
        State::Running if row.call.kind == Kind::Command => said
            .strip_prefix("Running ")
            .map(|command| format!("Ran {command}")),
        State::Done(_) | State::Unchanged | State::Exited(0) => {
            (!said.starts_with("Running ")).then_some(said)
        }
        _ => None,
    }
}

/// How a row's words are coloured: its own colour, what a failure is said in,
/// and a command's words.
struct Paint<'a> {
    base: &'static str,
    failure: &'static str,
    reset: &'static str,
    commands: Option<(&'a Colours, Palette)>,
    /// Whether a file's name links to it.
    links: bool,
}

impl<'a> Paint<'a> {
    /// The words alone.
    const PLAIN: Paint<'static> = Paint {
        base: "",
        failure: "",
        reset: "",
        commands: None,
        links: false,
    };

    fn block(palette: Palette, colours: &'a Colours) -> Self {
        Self {
            base: palette.statusline(),
            failure: palette.dim(),
            reset: palette.reset(),
            commands: Some((colours, palette)),
            links: true,
        }
    }

    /// `text`, which says that something failed.
    fn failed(&self, text: &str) -> String {
        if self.failure == self.base || text.is_empty() {
            return text.to_string();
        }
        format!("{}{text}{}{}", self.failure, self.reset, self.base)
    }

    /// A command, or one step of one, with its words coloured.
    fn command(&self, text: &str) -> String {
        let Some((colours, palette)) = self.commands else {
            return text.to_string();
        };
        let key = (text.to_string(), palette.mode == Mode::Light);
        if let Some(known) = colours.borrow().get(&key) {
            return known.clone();
        }
        let painted = highlighted(text, self.base, palette);
        colours.borrow_mut().insert(key, painted.clone());
        painted
    }

    /// Each step is coloured on its own, so each one's program is.
    fn steps(&self, named: &Named) -> String {
        let mut out = String::new();
        if named.earlier > 0 {
            out.push_str(&format!("+{}, ", named.earlier));
        }
        for (index, step) in named.steps.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&self.command(&spelled_whole(step)));
        }
        if named.more > 0 {
            out.push_str(&format!(" +{} more", named.more));
        }
        out
    }

    /// A file by its name, linked to the file itself where that is safe.
    fn file(&self, name: &str, file: Option<&str>) -> String {
        match file
            .filter(|_| self.links)
            .and_then(|file| link_to(name, file))
        {
            Some(uri) => format!("{}{name}{}", hyperlink::open("", &uri), hyperlink::CLOSE),
            None => name.to_string(),
        }
    }
}

/// Endings of files that macOS runs, installs or follows when one is opened,
/// so a click on a link to one would act on it.
const RUNNABLE: [&str; 18] = [
    "app",
    "command",
    "tool",
    "terminal",
    "workflow",
    "action",
    "pkg",
    "mpkg",
    "scpt",
    "scptd",
    "applescript",
    "jar",
    "fileloc",
    "inetloc",
    "webloc",
    "prefpane",
    "saver",
    "kext",
];

/// Whether a click may open a file of this name. One with no ending can be a
/// program, which opens in a terminal and runs, and nothing here can tell.
fn opens_safely(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ending| ending.to_str())
        .is_some_and(|ending| {
            !RUNNABLE
                .iter()
                .any(|known| ending.eq_ignore_ascii_case(known))
        })
}

/// The link of a row's file name: to the file the tool resolved and never to
/// the path the model named, where a symlink can point to a program. Both
/// names must open safely.
fn link_to(name: &str, file: &str) -> Option<String> {
    let safe = opens_safely(name)
        && opens_safely(base_name(file))
        && !file.contains(['\\', '\u{2026}'])
        && !file.chars().any(char::is_control);
    safe.then(|| hyperlink::file_uri(Path::new(file))).flatten()
}

/// `command` with its shell words coloured and everything between them in
/// `base`, or `command` as it is when there is nothing in it to colour.
fn highlighted(command: &str, base: &str, palette: Palette) -> String {
    let Some(profile) = code_highlight_languages::resolve("sh") else {
        return command.to_string();
    };
    let light = palette.mode == Mode::Light;
    let variant = if light { Variant::Light } else { Variant::Dark };
    let theme = syntax::builtin(light);
    if code_highlight::highlight(command, profile, variant, None, &theme) == command {
        return command.to_string();
    }
    code_highlight::highlight(command, profile, variant, Some(base), &theme)
}

/// A row's words, in the order they give way when there is too little room.
#[derive(Default)]
struct Text {
    /// What it says. This is cut first.
    body: String,
    /// What stays: ` · 3 calls`, a change's ` +4/-2`.
    tail: String,
    /// Why its latest call failed.
    reason: String,
    /// The body with one step fewer each time, which a failed command tries so
    /// that its reason fits.
    fewer: Vec<String>,
    /// The fewest cells of the body a failed change keeps before its reason:
    /// a reason does not say which file.
    least: usize,
}

impl Row<'_> {
    fn text(&self, paint: &Paint<'_>, cols: u16) -> Text {
        if self.same == Same::Skill {
            return self.name_list(paint, cols);
        }
        if self.preparing > 0 && self.call.state == State::Pending {
            return self.preparing_text(paint, cols);
        }
        if self.lists_names() {
            return self.name_list(paint, cols);
        }
        if self.same == Same::Commands {
            return self.commands_text(paint, cols);
        }
        self.own_text(paint)
    }

    /// `Read +3, c.rs, d.rs`: the newest names that fit, the oldest left out
    /// first and counted. The last is the newest call's, which may still run.
    fn name_list(&self, paint: &Paint<'_>, cols: u16) -> Text {
        let preparing = self.preparing > 0;
        let head = match self.call.kind {
            Kind::Read if preparing => "Preparing to read ",
            Kind::Read => "Read ",
            Kind::Glob if preparing => "Preparing to match ",
            Kind::Glob => "Matched ",
            Kind::Skill => match (self.call.state.settled(), self.names.len()) {
                (false, 1) => "Reading skill ",
                (false, _) => "Reading skills ",
                (true, 1) => "Read skill ",
                (true, _) => "Read skills ",
            },
            _ if preparing => "Preparing to search ",
            _ => "Searched ",
        };
        let names: Vec<String> = self
            .names
            .iter()
            .map(|call| match call.kind {
                Kind::Read => paint.file(call.name(), call.file.as_deref()),
                _ => call.name().to_string(),
            })
            .collect();
        // The connector and its space are the row's first two cells.
        let room = usize::from(cols).saturating_sub(2).max(1);
        let mut used = cells(head);
        let mut kept = 0;
        for name in names.iter().rev() {
            let left_out = names.len() - kept - 1;
            let count = if left_out == 0 {
                0
            } else {
                cells(&format!("+{left_out}, "))
            };
            let wide = cells(name) + if kept > 0 { 2 } else { 0 };
            if kept > 0 && used + count + wide > room {
                break;
            }
            used += wide;
            kept += 1;
        }
        let left_out = names.len() - kept;
        let count = if left_out == 0 {
            String::new()
        } else {
            format!("+{left_out}, ")
        };
        Text {
            body: format!("{head}{count}{}", names[left_out..].join(", ")),
            ..Text::default()
        }
    }

    /// `Ran +2, git status, sed · 5 calls`. A narrow row leaves out its
    /// oldest steps first.
    fn commands_text(&self, paint: &Paint<'_>, cols: u16) -> Text {
        let label = self.label();
        let mut named =
            short_command::together(self.commands.iter().filter_map(|call| call.steps()));
        let tail = format!(" \u{b7} {} calls", self.all_calls());
        let room = usize::from(cols).saturating_sub(4).max(1);
        let mut body = format!("{label} {}", paint.steps(&named));
        while named.steps.len() > 1 && cells(&body) + cells(&tail) > room {
            named.steps.remove(0);
            named.earlier += 1;
            body = format!("{label} {}", paint.steps(&named));
        }
        Text {
            body,
            tail,
            ..Text::default()
        }
    }

    /// A row whose latest call the model is still writing.
    fn preparing_text(&self, paint: &Paint<'_>, cols: u16) -> Text {
        if self.lists_names() && self.preparing == self.calls {
            return self.name_list(paint, cols);
        }
        let completed = self.all_calls() - self.preparing;
        let one = self.call_words(paint);
        let changes = matches!(self.same, Same::Change { .. });
        if changes && completed > 0 && self.call.target().is_none() {
            // The file it changed already, and that another change comes.
            let verb = if self.writes == completed {
                "Wrote"
            } else {
                "Edited"
            };
            let name = self.named.first().map_or("", |named| base_name(named));
            return Text {
                body: format!(
                    "{verb} {}{}",
                    paint.file(name, self.file),
                    counts(self.changes)
                ),
                tail: format!(" \u{b7} {one}"),
                ..Text::default()
            };
        }
        let body = match (self.preparing, self.call.kind) {
            (1, _) => one,
            (many, Kind::Command) => format!("Writing {many} commands"),
            (many, Kind::Edit) if self.call.target().is_some() => {
                format!("Writing {many} edits for {}", self.call.name())
            }
            (many, _) => format!("{one} \u{b7} {many} calls"),
        };
        let tail = match completed {
            0 => String::new(),
            _ if changes => counts(self.changes),
            completed => format!(" \u{b7} {completed} completed"),
        };
        Text {
            body,
            tail,
            ..Text::default()
        }
    }

    /// The verb of a command's row: how its latest call stands.
    fn label(&self) -> String {
        let presentation = self.call.shown.presentation;
        match self.call.state {
            State::Pending if self.call.follows_up() => presentation.running.to_string(),
            State::Pending => "Writing a command:".to_string(),
            State::Exited(code) if code != 0 => format!("Exited {code}"),
            State::Signalled(signal) => format!("Signaled {signal}"),
            State::TimedOut => "Timed out".to_string(),
            State::Denied => "Denied".to_string(),
            State::Cancelled => "Cancelled".to_string(),
            State::Failed => "Couldn't run".to_string(),
            // A check says how its command stands, so that the row keeps one
            // verb while that runs.
            State::StillRunning if !self.call.checks() => "Still running".to_string(),
            State::StillRunning if self.turn_over => "Waited for".to_string(),
            State::Exited(_) if self.call.checks() => {
                let run = terminal::TERMINAL.presentation();
                if self.open { run.running } else { run.done }.to_string()
            }
            State::Running | State::StillRunning => presentation.running.to_string(),
            _ if self.call.follows_up() => presentation.done.to_string(),
            // The model may add the next command to this row.
            _ if self.open => presentation.running.to_string(),
            _ => presentation.done.to_string(),
        }
    }

    /// What the row's latest call does or did.
    fn call_words(&self, paint: &Paint<'_>) -> String {
        let call = self.call;
        let presentation = call.shown.presentation;
        let name = call.name();
        let file = |name: &str| paint.file(name, self.file.or(call.file.as_deref()));
        match call.kind {
            Kind::Command => {
                let steps = call.steps();
                if call.state == State::Pending && !call.follows_up() {
                    return match steps.and_then(Steps::preview) {
                        Some(named) => format!("{} {}", self.label(), paint.steps(&named)),
                        None => "Writing a command".to_string(),
                    };
                }
                let command = match steps.and_then(|steps| steps.short(name)) {
                    Some(named) => paint.steps(&named),
                    None => paint.command(name),
                };
                format!("{} {command}", self.label())
            }
            Kind::Mcp => words::line(call.state.stand(), call.mcp_words()),
            kind => {
                let shown = match kind {
                    Kind::Read | Kind::Write | Kind::Edit => file(name),
                    Kind::Load => words::definition(call.mcp_words()),
                    _ => name.to_string(),
                };
                let verb: Cow<'static, str> = match &call.state {
                    State::Pending => return self.pending_words(&shown),
                    State::Running => presentation.running.into(),
                    State::Denied => "Denied".into(),
                    State::Cancelled => "Cancelled".into(),
                    // The tool's own sentence: the verb would claim a change
                    // that was not made.
                    State::Unchanged => {
                        return format!(
                            "No changes to {shown}; it already contains the requested content"
                        )
                    }
                    state if state.failed() => format!("Couldn't {}", kind.verb()).into(),
                    _ => presentation.done.into(),
                };
                format!("{verb} {shown}{}", self.lines_read())
            }
        }
    }

    /// What a call the model is writing will do.
    fn pending_words(&self, shown: &str) -> String {
        let named = self.call.target().is_some();
        let to = match self.call.kind {
            Kind::Write if named => return format!("Writing {shown}"),
            Kind::Write => return "Writing a file".to_string(),
            Kind::Edit if named => return format!("Writing an edit for {shown}"),
            Kind::Edit => return "Writing an edit".to_string(),
            kind => kind.verb(),
        };
        format!("Preparing to {to} {shown}")
    }

    /// Which lines a single read asked for: ` L15-200`, ` L15+`.
    fn lines_read(&self) -> String {
        let About::Lines { first, count } = self.call.shown.about else {
            return String::new();
        };
        let done = self.call.state.completed() && self.calls == 1;
        let from = first.unwrap_or(1);
        match count {
            _ if !done => String::new(),
            Some(count) if count > 0 => {
                format!(" L{from}-{}", from.saturating_add(count - 1))
            }
            _ if from > 1 => format!(" L{from}+"),
            _ => String::new(),
        }
    }

    /// A row that says what one call did, and how many did it.
    fn own_text(&self, paint: &Paint<'_>) -> Text {
        let call = self.call;
        let failed = call.state.failed();
        let mut body = self.call_words(paint);
        if failed && (call.kind != Kind::Command || call.never_ran()) {
            body = paint.failed(&body);
        }
        // Folders tell the calls of one search apart.
        let several = self.folders.len() > 1;
        if several {
            body.push_str(&format!(" in {}", folder_names(&self.folders)));
        }
        let change = call.kind.changes_a_file();
        let mut tail = String::new();
        if change {
            tail.push_str(&match (&self.same, &call.state) {
                (Same::Change { .. }, _) => counts(self.changes),
                (_, State::Done(Some(changes))) => counts(*changes),
                _ => String::new(),
            });
        }
        tail.push_str(&self.note(several));
        if self.failed_changes > 0 {
            tail.push_str(&format!(" \u{b7} {} failed", self.failed_changes));
        }
        if call.state == State::Denied && call.kind == Kind::Mcp {
            tail.push_str(" \u{b7} denied");
        }
        // Why a call failed is most often the model's to mend, which it does
        // in its next one, so a row says only that it failed. A command says
        // why, since how it ended is what it did; so does a change, since the
        // one that was meant may be missing; and so does a call its turn ended
        // on.
        let says_why = failed && (call.command_failed() || change || self.ends_turn);
        let reason = call.why().filter(|_| says_why).unwrap_or_default();
        let fewer = if reason.is_empty() || call.kind != Kind::Command {
            Vec::new()
        } else {
            let short = call.steps().and_then(|steps| steps.short(call.name()));
            std::iter::successors(short.and_then(|named| named.fewer()), Named::fewer)
                .map(|named| format!("{} {}", self.label(), paint.steps(&named)))
                .collect()
        };
        let least = if change && failed {
            cells(&body) - cells(call.name()) + cells(call.name()).min(REASON_CELLS)
        } else {
            0
        };
        Text {
            body,
            tail,
            reason,
            fewer,
            least,
        }
    }

    /// How many calls the row stands for, in its kind's words.
    fn note(&self, several_folders: bool) -> String {
        if self.repeats > 0 {
            return format!(" \u{b7} {} calls", self.all_calls());
        }
        if self.calls < 2 {
            return match self.tries {
                0 | 1 => String::new(),
                tries => format!(" \u{b7} {} try", ordinal(tries)),
            };
        }
        match self.same {
            _ if self.session.is_some() => format!(" \u{b7} {} calls", self.calls),
            Same::Session(_) => format!(" \u{b7} {} calls", self.calls),
            Same::Command(_) if self.failures > 0 && self.call.state.completed() => {
                format!(
                    " \u{d7}{} \u{b7} passed on the {} run",
                    self.calls,
                    ordinal(self.calls)
                )
            }
            Same::Command(_) | Same::Mcp(_) => format!(" \u{d7}{}", self.calls),
            Same::Search(_) if !several_folders => format!(" \u{d7}{}", self.calls),
            Same::Read => format!(" \u{b7} {} parts", self.calls),
            Same::Change { .. } => {
                let what = match self.writes {
                    0 => "edits",
                    writes if writes == self.calls => "writes",
                    _ => "changes",
                };
                format!(" \u{b7} {} {what}", self.calls)
            }
            _ => String::new(),
        }
    }

    /// The row at `cols`, behind `lead` and with `mark` after it.
    fn line(&self, lead: &str, mark: &str, paint: &Paint<'_>, cols: u16) -> String {
        let text = self.text(paint, cols);
        let whole = format!("{lead}{}", text.body);
        let tail = format!("{}{mark}", text.tail);
        if text.reason.is_empty() {
            return keeping_tail(&whole, &tail, cols, paint.base);
        }
        let separator = " \u{b7} ";
        let room = usize::from(cols);
        let reason = |cut: &str, body: String| {
            format!("{body}{}{separator}{}{mark}", paint.base, paint.failed(cut))
        };
        let beside = cells(mark) + cells(separator) + cells(&text.reason);
        // A change keeps the start of its file's name before its reason.
        if text.least > 0 && room.saturating_sub(beside) >= cells(lead) + text.least {
            let body = keeping_tail(&whole, &text.tail, (room - beside) as u16, paint.base);
            return reason(&text.reason, body);
        }
        // A command names fewer of its steps until its whole reason fits.
        let limit = room.saturating_sub(cells(mark)) as u16;
        let all_steps = keeping_tail(&whole, &text.tail, limit, paint.base);
        let mut body = all_steps.clone();
        for fewer in &text.fewer {
            if cells(&body) + beside <= room {
                break;
            }
            body = keeping_tail(&format!("{lead}{fewer}"), &text.tail, limit, paint.base);
        }
        let used = cells(&body) + cells(mark) + cells(separator);
        if used + REASON_CELLS > room {
            return format!("{all_steps}{mark}");
        }
        reason(&cut(&text.reason, (room - used) as u16), body)
    }
}

/// `2nd`, `3rd`, `11th`.
fn ordinal(number: usize) -> String {
    let ending = match (number % 100, number % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{number}{ending}")
}

/// A change's lines as a row says them: ` +4/-28`.
fn counts(changes: LineChanges) -> String {
    match (changes.added, changes.removed) {
        (0, 0) => String::new(),
        (added, 0) => format!(" +{added}"),
        (0, removed) => format!(" -{removed}"),
        (added, removed) => format!(" +{added}/-{removed}"),
    }
}

/// The folders of one search by the parts of their paths that differ, the
/// newest three, and `.` for a search that named none.
fn folder_names(folders: &[&str]) -> String {
    let parts = |path: &str| path.split('/').map(str::to_string).collect::<Vec<_>>();
    let first = parts(folders[0]);
    let shared = folders[1..]
        .iter()
        .map(|folder| {
            let other = parts(folder);
            first.iter().zip(&other).take_while(|(a, b)| a == b).count()
        })
        .min()
        .unwrap_or(0);
    let name = |folder: &str| {
        if folder.is_empty() {
            return ".".to_string();
        }
        let rest = parts(folder)
            .split_off(shared.min(parts(folder).len()))
            .join("/");
        inline(if rest.is_empty() {
            base_name(folder)
        } else {
            &rest
        })
    };
    let shown = folders.len().min(short_command::NAMED);
    let left_out = folders.len() - shown;
    let names: Vec<String> = folders[left_out..]
        .iter()
        .map(|folder| name(folder))
        .collect();
    match left_out {
        0 => names.join(", "),
        count => format!("+{count}, {}", names.join(", ")),
    }
}

fn cells(text: &str) -> usize {
    usize::from(wrap::width(text))
}

/// `text` in `cols` cells, with an ellipsis in the last where it was cut. A
/// link the cut falls in ends before the ellipsis, and so does a colour.
fn cut(text: &str, cols: u16) -> String {
    if wrap::width(text) <= cols {
        return text.to_string();
    }
    if cols == 0 {
        return String::new();
    }
    let kept = super::frame::clip(text, cols - 1);
    let mut out = kept.to_string();
    let opens = kept.rfind(hyperlink::PREFIX);
    if opens.is_some_and(|at| !kept[at..].starts_with(hyperlink::CLOSE)) {
        out.push_str(hyperlink::CLOSE);
    }
    out.push('\u{2026}');
    if out.contains("\u{1b}[") {
        out.push_str("\u{1b}[0m");
    }
    out
}

/// `body` cut so that `tail` still fits after it: how many calls a row stands
/// for and what it changed stay when a long command is cut. A tail that would
/// take more than half the row is cut with the rest.
fn keeping_tail(body: &str, tail: &str, cols: u16, base: &str) -> String {
    let wide = cells(tail);
    if cells(body) + wide <= usize::from(cols) {
        return format!("{body}{tail}");
    }
    if wide * 2 > usize::from(cols) {
        return cut(&format!("{body}{tail}"), cols);
    }
    let body = cut(body, cols - wide as u16);
    // What was cut may have ended the row's own colour.
    let base = if body.ends_with("\u{1b}[0m") {
        base
    } else {
        ""
    };
    format!("{body}{base}{tail}")
}

/// A kind of work a header names, in the order that breaks a tie.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Changes,
    Commands,
    Sessions,
    Mcp,
    Loads,
    Skills,
    Finds,
    Reads,
    Searches,
    Folders,
}

const WORK: [Work; 10] = [
    Work::Changes,
    Work::Commands,
    Work::Sessions,
    Work::Mcp,
    Work::Loads,
    Work::Skills,
    Work::Finds,
    Work::Reads,
    Work::Searches,
    Work::Folders,
];

/// What a group, or a turn, did.
#[derive(Debug, Default)]
struct Tally {
    changed: HashSet<String>,
    changes: usize,
    writes: usize,
    changing: usize,
    lines: LineChanges,
    read: HashSet<String>,
    searched: HashSet<String>,
    lists: usize,
    commands: usize,
    commands_running: usize,
    /// Commands that go on after their calls.
    commands_going_on: usize,
    /// The commands that calls were about that ran none.
    followed: HashSet<u64>,
    /// Whether the latest command that ended failed: where the work ended, and
    /// not every try on the way.
    last_failed: Option<bool>,
    mcp: usize,
    loads: usize,
    loading: usize,
    skills: usize,
    reading_skills: usize,
    finds: usize,
    folders: usize,
    pending: usize,
    /// Calls that failed and are no command.
    other_failures: usize,
}

impl Tally {
    fn note(&mut self, call: &Call) {
        let running = call.state == State::Running;
        match call.state {
            State::Pending if call.kind == Kind::Skill => {
                self.skills += 1;
                self.reading_skills += 1;
                return;
            }
            State::Pending => {
                self.pending += 1;
                return;
            }
            // Neither did its work, and one that failed did not either.
            State::Denied | State::Cancelled => return,
            _ if call.state.failed() && !call.command_failed() => {
                self.other_failures += 1;
                return;
            }
            _ => {}
        }
        let target = || call.target().unwrap_or_default().to_string();
        match call.kind {
            Kind::Write | Kind::Edit => {
                self.changes += 1;
                self.changing += usize::from(running);
                self.writes += usize::from(call.kind == Kind::Write);
                self.changed
                    .extend(call.changed_file().map(Cow::into_owned));
                if let State::Done(Some(changes)) = &call.state {
                    self.lines.added = self.lines.added.saturating_add(changes.added);
                    self.lines.removed = self.lines.removed.saturating_add(changes.removed);
                }
            }
            Kind::Command if call.follows_up() => {
                self.followed.extend(call.command_key());
                match call.state {
                    State::Running => {}
                    State::StillRunning => self.commands_going_on += 1,
                    _ => self.last_failed = Some(call.state.failed()),
                }
            }
            Kind::Command => {
                self.commands += 1;
                match call.state {
                    State::Running => self.commands_running += 1,
                    State::StillRunning => self.commands_going_on += 1,
                    _ => self.last_failed = Some(call.state.failed()),
                }
            }
            Kind::Read => {
                self.read.insert(target());
            }
            Kind::Glob | Kind::Grep => {
                self.searched
                    .insert(format!("{:?}\u{0}{}", call.kind, target()));
            }
            Kind::List => self.lists += 1,
            Kind::Mcp => self.mcp += 1,
            Kind::Load => {
                self.loads += 1;
                self.loading += usize::from(running);
            }
            Kind::Skill | Kind::SkillFile => {
                self.skills += 1;
                self.reading_skills += usize::from(running);
            }
            Kind::Find => self.finds += 1,
            Kind::Folder => self.folders += 1,
        }
    }

    fn amount(&self, work: Work) -> usize {
        match work {
            Work::Changes => match self.changed.len() {
                0 => self.changes,
                files => files,
            },
            Work::Commands => self.commands,
            // What was done to the group's own commands is part of them.
            Work::Sessions if self.commands > 0 => 0,
            Work::Sessions => self.followed.len(),
            Work::Mcp => self.mcp,
            Work::Loads => self.loads,
            Work::Skills => self.skills,
            Work::Finds => self.finds,
            Work::Reads => self.read.len(),
            Work::Searches => self.searched.len() + self.lists,
            Work::Folders => self.folders,
        }
    }

    /// `read files`, `ran a command`: `a` for one, the plural for more, and no
    /// number.
    fn words(&self, work: Work) -> &'static str {
        let one = self.amount(work) == 1;
        let pick = |single: &'static str, many: &'static str| if one { single } else { many };
        match work {
            Work::Changes => match (self.writes == self.changes, self.changing > 0) {
                (true, true) => pick("writing a file", "writing files"),
                (true, false) => pick("wrote a file", "wrote files"),
                (false, true) => pick("editing a file", "editing files"),
                (false, false) => pick("edited a file", "edited files"),
            },
            Work::Commands if self.commands_running == self.commands => {
                pick("running a command", "running commands")
            }
            Work::Commands => pick("ran a command", "ran commands"),
            Work::Sessions => pick("checked a shell session", "checked shell sessions"),
            Work::Mcp => pick("used an MCP tool", "used MCP tools"),
            Work::Loads if self.loading == self.loads => pick("loading a tool", "loading tools"),
            Work::Loads => pick("loaded a tool", "loaded tools"),
            Work::Skills if self.reading_skills > 0 => pick("reading a skill", "reading skills"),
            Work::Skills => pick("read a skill", "read skills"),
            Work::Finds => "searched skills and tools",
            Work::Reads => pick("read a file", "read files"),
            Work::Searches => "searched",
            Work::Folders => pick("created a folder", "created folders"),
        }
    }

    /// What the group did, as a short sentence. `None` when it did nothing a
    /// sentence can say: every call was refused or stopped.
    fn header(
        &self,
        outcome: &Endings,
        collapsed: bool,
        open: bool,
        paint: &Paint<'_>,
        cols: u16,
    ) -> Option<String> {
        let mut kinds: Vec<Work> = WORK
            .into_iter()
            .filter(|work| self.amount(*work) > 0)
            .collect();
        // Edits first, since they are what the group changed; then the most
        // work, and a tie in the order above.
        kinds.sort_by_key(|work| {
            (
                *work != Work::Changes,
                std::cmp::Reverse(self.amount(*work)),
            )
        });
        let mut states = outcome.clone();
        let mut lead = String::from("\u{25cf} ");
        let mut parts: Vec<String> = Vec::new();
        let mut commands_in = None;
        let mut folded = false;
        if let Some((first, rest)) = kinds.split_first() {
            let words = self.words(*first);
            lead.push_str(&words[..1].to_uppercase());
            lead.push_str(&words[1..]);
            if collapsed && *first == Work::Changes {
                lead.push_str(&spaced_counts(self.lines));
            }
            let named = rest.len().min(HEADER_KINDS - 1);
            for (index, work) in rest[..named].iter().enumerate() {
                if matches!(work, Work::Commands | Work::Sessions) {
                    commands_in = Some(index);
                }
                parts.push(format!(", {}", self.words(*work)));
            }
            if rest.len() > named {
                parts.push(", and more".to_string());
                folded = rest[named..]
                    .iter()
                    .any(|work| matches!(work, Work::Commands | Work::Sessions));
            }
        } else if self.other_failures > 0 {
            let calls = if self.other_failures == 1 {
                "call"
            } else {
                "calls"
            };
            lead.push_str(&format!("{} {calls} failed", self.other_failures));
            states.failed = 0;
        } else if self.pending > 0 {
            let calls = if self.pending == 1 {
                "tool call"
            } else {
                "tool calls"
            };
            lead.push_str(&format!("Preparing {} {calls}", self.pending));
            states.pending = 0;
        } else {
            return None;
        }
        let mark = match self.last_failed {
            Some(true) if !folded => format!(" {}", paint.failed("\u{2717}")),
            Some(false)
                if !folded && self.commands_running + self.commands_going_on == 0 && !open =>
            {
                " \u{2713}".to_string()
            }
            _ => String::new(),
        };
        // The mark says how the commands ended, so it shows only beside them.
        // Without it a last failure is counted with the others.
        let marked = states.words(false);
        let unmarked = states.words(true);
        for kept in (0..=parts.len()).rev() {
            let shows = !folded && commands_in.is_none_or(|at| at < kept);
            let more = if kept < parts.len() { " \u{2026}" } else { "" };
            let (mark, states) = if shows {
                (mark.as_str(), &marked)
            } else {
                ("", &unmarked)
            };
            let line = format!("{lead}{}{more}{mark}{states}", parts[..kept].concat());
            if cells(&line) <= usize::from(cols) {
                return Some(line);
            }
        }
        let tail = if commands_in.is_none() && !folded {
            format!("{mark}{marked}")
        } else {
            unmarked
        };
        Some(keeping_tail(&lead, &tail, cols, ""))
    }
}

/// ` +3 -1`, as a header and a turn's last line say it.
fn spaced_counts(changes: LineChanges) -> String {
    let count = |sign: char, lines: usize| match lines {
        0 => String::new(),
        lines => format!(" {sign}{lines}"),
    };
    format!(
        "{}{}",
        count('+', changes.added),
        count('-', changes.removed)
    )
}

/// What a turn did, for its last line: `1 file changed +2 -1 · ran 2
/// commands · `.
#[derive(Debug, Default)]
pub(crate) struct Recap(Tally);

impl Recap {
    /// Counts a call that has ended, once.
    pub(crate) fn note(&mut self, shown: Shown, finished: Finished) {
        let mut call = Call::new(String::new(), shown, State::Running);
        call.settle(finished);
        self.0.note(&call);
    }

    pub(crate) fn words(&self) -> String {
        let tally = &self.0;
        let files = |count: usize| if count == 1 { "file" } else { "files" };
        let mut out = String::new();
        let changed = tally.amount(Work::Changes);
        if changed > 0 {
            let lines = spaced_counts(tally.lines);
            out.push_str(&format!(
                "{changed} {} changed{lines} \u{b7} ",
                files(changed)
            ));
        }
        if tally.commands > 0 {
            let ran = if out.is_empty() { "Ran" } else { "ran" };
            let commands = if tally.commands == 1 {
                "command"
            } else {
                "commands"
            };
            out.push_str(&format!("{ran} {} {commands} \u{b7} ", tally.commands));
        }
        let read = tally.read.len();
        if out.is_empty() && read > 0 {
            out.push_str(&format!("Explored {read} {} \u{b7} ", files(read)));
        }
        out
    }
}

/// How the calls of a group ended that did not do their work, for its header.
#[derive(Debug, Clone, Default)]
struct Endings {
    /// Failed rows but the last command's.
    failed: usize,
    /// Whether the last command's row failed, which the mark says.
    last_failed: bool,
    timed_out: usize,
    denied: usize,
    cancelled: usize,
    pending: usize,
}

impl Endings {
    /// ` · 1 failed · 2 denied`. A last failure the mark says is
    /// counted only beside others, so that the count is the failed rows'.
    fn words(&self, mark_is_missing: bool) -> String {
        let last = usize::from(self.last_failed);
        let failed = match self.failed {
            0 if !mark_is_missing => 0,
            failed => failed + last,
        };
        let mut out = String::new();
        for (count, word) in [
            (failed, "failed"),
            (self.timed_out, "timed out"),
            (self.denied, "denied"),
            (self.cancelled, "cancelled"),
        ] {
            if count > 0 {
                out.push_str(&format!(" \u{b7} {count} {word}"));
            }
        }
        out.push_str(&preparing_note(self.pending));
        out
    }
}

fn preparing_note(calls: usize) -> String {
    match calls {
        0 => String::new(),
        1 => " \u{b7} preparing 1 call".to_string(),
        calls => format!(" \u{b7} preparing {calls} calls"),
    }
}

impl Call {
    fn settle(&mut self, finished: Finished) {
        self.state = match finished.outcome {
            Outcome::Unchanged => State::Unchanged,
            Outcome::Denied => State::Denied,
            Outcome::Exited(code) => State::Exited(code),
            Outcome::Signalled(signal) => State::Signalled(signal),
            Outcome::Running => State::StillRunning,
            Outcome::TimedOut => State::TimedOut,
            Outcome::Cancelled => State::Cancelled,
            Outcome::Finished if finished.ok => State::Done(finished.changes),
            Outcome::Finished => State::Failed,
        };
        self.reason = finished.reason;
        self.file = finished.file;
    }
}

/// One row of a block before the two modes are put side by side.
struct Line {
    text: String,
    kind: DocumentRow,
    /// What a header reads once its rows are collapsed away.
    folded: Option<String>,
}

impl ToolGroup {
    /// Records a call the model has written and that has not begun, or one
    /// whose words say more of it than before. A question is not recorded at
    /// all: it is never part of a group, and its answer is the question
    /// surface's to show.
    pub(crate) fn prepare(&mut self, id: String, shown: Shown) {
        self.put(id, shown, State::Pending);
    }

    /// Records a call that started.
    pub(crate) fn start(&mut self, id: String, shown: Shown) {
        self.put(id, shown, State::Running);
    }

    fn put(&mut self, id: String, shown: Shown, state: State) {
        if shown.presentation.activity == Activity::Ask {
            return;
        }
        let waiting = self
            .calls
            .iter_mut()
            .find(|call| call.id == id && call.state == State::Pending);
        match waiting {
            Some(call) => {
                let own_row = call.own_row;
                *call = Call::new(id, shown, state);
                call.own_row = own_row;
            }
            None => self.calls.push(Call::new(id, shown, state)),
        }
    }

    /// Forgets the calls that have not begun: the answer they were part of is
    /// not going to be used. Says whether there were any.
    pub(crate) fn drop_prepared(&mut self) -> bool {
        let before = self.calls.len();
        self.calls.retain(|call| call.state != State::Pending);
        self.calls.len() != before
    }

    /// Settles the running call `id`, and answers with what it was shown as.
    ///
    /// `None` is an answer: a question's result, or a call this group already
    /// settled another way.
    pub(crate) fn finish(&mut self, id: &str, finished: Finished) -> Option<Shown> {
        let call = self
            .calls
            .iter_mut()
            .find(|call| call.id == id && call.state == State::Running)?;
        call.settle(finished);
        Some(call.shown.clone())
    }

    /// Whether the model has written `id` and the group shows it.
    pub(crate) fn holds(&self, id: &str) -> bool {
        self.calls.iter().any(|call| call.id == id)
    }

    /// Settles every call that has not ended as cancelled, and answers with
    /// their ids: the turn they belonged to has stopped.
    pub(crate) fn cancel_running(&mut self) -> Vec<String> {
        self.calls
            .iter_mut()
            .filter(|call| !call.state.settled())
            .map(|call| {
                call.state = State::Cancelled;
                call.id.clone()
            })
            .collect()
    }

    /// Draws the block as its header alone, or as the header and its rows. Read
    /// by the next [`Self::redraw`].
    pub(crate) fn set_collapsed(&mut self, collapsed: bool) {
        self.collapsed = collapsed;
    }

    /// The columns the next [`Self::redraw`] lays the rows out for.
    pub(crate) fn set_cols(&mut self, cols: u16) {
        self.cols = cols;
    }

    /// Whether a file change is being reviewed on the screen now.
    pub(crate) fn set_reviewing(&mut self, reviewing: bool) {
        self.reviewing = reviewing;
    }

    /// The model has moved on: no call joins the group any more. `turn_over`:
    /// its turn ended, too, with no other call.
    pub(crate) fn close(&mut self, turn_over: bool) {
        self.stage = if turn_over || self.last_of_turn {
            Stage::TurnOver
        } else {
            Stage::MovedOn
        };
    }

    /// The ids of the group's calls that have not returned yet.
    pub(crate) fn running_ids(&self) -> impl Iterator<Item = &str> {
        self.calls
            .iter()
            .filter(|call| !call.state.settled())
            .map(|call| call.id.as_str())
    }

    /// Whether the group shows a call that has not begun.
    pub(crate) fn prepares(&self) -> bool {
        self.calls.iter().any(|call| call.state == State::Pending)
    }

    /// Whether any call of the group has not returned yet.
    pub(crate) fn running(&self) -> bool {
        self.calls.iter().any(|call| call.state == State::Running)
    }

    /// Whether a command is among the calls that have not returned: the one
    /// kind of call a stop reaches while it runs (a call that waits for one
    /// polls the turn's flag), so the one a keystroke may settle.
    pub(crate) fn running_command(&self) -> bool {
        self.calls.iter().any(|call| {
            call.state == State::Running && call.shown.presentation.activity == Activity::Command
        })
    }

    /// Whether the group's block is on the screen (or on its way there).
    pub(crate) fn drawn(&self) -> bool {
        !self.drawn.is_empty()
    }

    /// The block as it should stand now, or `None` when it is the one already
    /// there -- or when the group has nothing to show.
    ///
    /// `trailer` is what was written under the group while it was open, already
    /// laid out, and is the block's last rows: the group goes on growing above
    /// them.
    pub(crate) fn redraw(&mut self, palette: Palette, trailer: &[String]) -> Option<Block> {
        let mut block = self.block(palette);
        if block.rows.is_empty() && trailer.is_empty() {
            // The calls it showed are not to be made: it gives its rows back.
            let drawn = !std::mem::take(&mut self.drawn).is_empty();
            return drawn.then_some(block);
        }
        block.rows.extend_from_slice(trailer);
        block.kinds.resize(block.rows.len(), DocumentRow::Plain);
        block.redraws.resize(block.rows.len(), None);
        let retries = Retries::of(&self.calls, self.stage == Stage::Open);
        let began: Vec<usize> = rows(
            &self.calls,
            &retries,
            self.stage == Stage::Open,
            self.reviewing,
        )
        .iter()
        .map(|row| row.began)
        .collect();
        for index in began {
            self.calls[index].own_row = true;
        }
        if block.rows == self.drawn {
            return None;
        }
        self.drawn.clone_from(&block.rows);
        Some(block)
    }

    /// The group's own rows, each with how it is drawn in either mode.
    pub(crate) fn block(&self, palette: Palette) -> Block {
        let other = self.lines(Palette {
            mode: match palette.mode {
                Mode::Dark => Mode::Light,
                Mode::Light => Mode::Dark,
            },
        });
        let mut block = Block::default();
        for (line, other) in self.lines(palette).into_iter().zip(other) {
            // A stopped group's own line is not drawn again but recoloured, as
            // upstream rewrites that entry's bytes at a switch.
            let drawn = line.kind == DocumentRow::ToolGroup;
            let both = |mine: String, other: String| match palette.mode {
                Mode::Dark => Redraw::new(mine, other),
                Mode::Light => Redraw::new(other, mine),
            };
            block.redraws.push(drawn.then(|| {
                let redraw = both(line.text.clone(), other.text);
                match line.folded.zip(other.folded) {
                    Some((mine, other)) => redraw.folding_to(both(mine, other)),
                    None => redraw,
                }
            }));
            block.kinds.push(line.kind);
            block.rows.push(line.text);
        }
        block
    }

    /// The rows of this closed group that say more once its turn has ended
    /// with no other call -- why the last one failed -- each as it is and as
    /// it will be.
    pub(crate) fn last_word(&mut self, palette: Palette) -> Vec<(Redraw, Redraw)> {
        let now = self.block(palette).redraws;
        let stage = std::mem::replace(&mut self.stage, Stage::TurnOver);
        let then = self.block(palette).redraws;
        self.stage = stage;
        now.into_iter()
            .zip(then)
            .filter_map(|(now, then)| now.zip(then))
            .filter(|(now, then)| now != then)
            .collect()
    }

    /// No call comes after the group's last in its turn, which a session read
    /// back from its log knows while the group is still open.
    pub(crate) fn ends_its_turn(&mut self) {
        self.last_of_turn = true;
    }

    /// What is left of this group once its block is closed: the calls that
    /// have not settled, with no block on the screen.
    ///
    /// They stay a group's because their results are still coming, and a
    /// result has to find the call it settles. The block they were drawn in is
    /// the terminal's now and keeps saying what was true when it closed; the
    /// next change draws them again under whatever closed it.
    pub(crate) fn unsettled(self) -> Self {
        Self {
            calls: self
                .calls
                .into_iter()
                .filter(|call| !call.state.settled())
                .map(|call| Call {
                    own_row: false,
                    ..call
                })
                .collect(),
            collapsed: self.collapsed,
            cols: self.cols,
            reviewing: self.reviewing,
            colours: self.colours,
            ..Self::default()
        }
    }

    /// The block: the header and its rows, a blank row, and where calls were
    /// stopped the one line that says so and a blank row under it.
    ///
    /// The blank row is the block's own and is there while it is open, because
    /// the block is the document's last thing and every block in this
    /// transcript ends on one: it is what stands between the group and the
    /// activity row under it, and between the group and whatever closes it.
    fn lines(&self, palette: Palette) -> Vec<Line> {
        let paint = Paint::block(palette, &self.colours);
        let open = self.stage == Stage::Open;
        let retries = Retries::of(&self.calls, open);
        let mut rows = rows(&self.calls, &retries, open, self.reviewing);
        if rows.is_empty() {
            return Vec::new();
        }
        let cols = match self.cols {
            0 => u16::MAX,
            cols => cols,
        };
        let line = |text: String, kind| Line {
            text,
            kind,
            folded: None,
        };
        let blank = || line(String::new(), DocumentRow::Plain);
        let mut header = |collapsed| {
            let header = self.header(&mut rows, &retries, &paint, cols, collapsed);
            match header.strip_prefix('\u{25cf}') {
                Some(rest) => format!(
                    "{}\u{25cf}{}{}{}{}{}",
                    palette.hint(),
                    palette.reset(),
                    // A header cut to two cells has none.
                    if rest.starts_with(' ') { " " } else { "" },
                    palette.statusline(),
                    rest.trim_start_matches(' '),
                    palette.reset()
                ),
                None => header,
            }
        };
        let mut lines = vec![Line {
            folded: (!self.collapsed).then(|| header(true)),
            ..line(header(self.collapsed), DocumentRow::ToolGroup)
        }];
        if self.collapsed {
            lines.push(blank());
            return lines;
        }
        if rows.len() > 1 {
            let last = rows.len() - 1;
            for (index, row) in rows.iter().enumerate() {
                let lead = if index == last {
                    "\u{2514} "
                } else {
                    "\u{251c} "
                };
                let text = row.line(lead, "", &paint, cols);
                // At its length: a row can be as long as its argument.
                lines.push(line(
                    [palette.statusline(), &text, palette.reset()].concat(),
                    DocumentRow::ToolGroup,
                ));
            }
        }
        lines.push(blank());
        if let Some(stopped) = self.stopped(palette, cols) {
            lines.push(line(stopped, DocumentRow::ToolStopped));
            lines.push(blank());
        }
        lines
    }

    /// The first row, uncoloured but for a command's words. A group of one row
    /// is that row: a header over it would say it twice.
    fn header(
        &self,
        rows: &mut [Row<'_>],
        retries: &Retries,
        paint: &Paint<'_>,
        cols: u16,
        collapsed: bool,
    ) -> String {
        let open = self.stage == Stage::Open && !self.reviewing;
        if let Some(last) = rows.last_mut() {
            last.open = open;
        }
        let mut tally = Tally::default();
        let mut endings = Endings::default();
        for (index, call) in self.calls.iter().enumerate() {
            if hidden(call, self.reviewing) {
                continue;
            }
            match call.state {
                State::TimedOut => endings.timed_out += 1,
                State::Denied => endings.denied += 1,
                State::Cancelled => endings.cancelled += 1,
                _ => {}
            }
            if !retries.gone(index) {
                tally.note(call);
            }
        }
        endings.pending = tally.pending;
        let last_call = self.calls.len().checked_sub(1);
        for row in rows.iter_mut() {
            row.turn_over = self.stage == Stage::TurnOver;
            row.ends_turn = self.stage == Stage::TurnOver
                && row.call.state.failed()
                && Some(row.index) == last_call;
            // No row says it in a collapsed group, so its header counts it.
            if collapsed && row.ends_turn && !row.call.command_failed() {
                endings.failed += 1;
            }
        }
        let last_command = rows.iter().rposition(|row| row.call.kind == Kind::Command);
        for (index, row) in rows.iter().enumerate() {
            if !row.call.command_failed() || row.call.state == State::TimedOut {
                continue;
            }
            if Some(index) == last_command {
                endings.last_failed = true;
            } else {
                endings.failed += 1;
            }
        }
        if let [row] = &*rows {
            if !collapsed || (row.same != Same::Commands && !row.lists_names()) {
                let passed = row.call.kind == Kind::Command && row.call.state.completed() && !open;
                let mut mark = if passed {
                    " \u{2713}".to_string()
                } else {
                    String::new()
                };
                if row.call.state != State::Pending {
                    mark.push_str(&preparing_note(tally.pending));
                }
                return row.line("\u{25cf} ", &mark, paint, cols);
            }
        }
        tally
            .header(&endings, collapsed, open, paint, cols)
            .unwrap_or_else(|| cut(&format!("\u{25cf} {}", counted(&self.calls)), cols))
    }

    /// The line under a group that says it was stopped, and asks what to do
    /// instead. One stop ends every call, so it asks once; it names what it
    /// stopped only when that is one call that is no command, whose row names
    /// it by its steps.
    fn stopped(&self, palette: Palette, cols: u16) -> Option<String> {
        let mut stopped = self
            .calls
            .iter()
            .filter(|call| call.state == State::Cancelled);
        let first = stopped.next()?;
        let reset = palette.reset();
        let base = palette.tool_output();
        let name = match (stopped.next(), first.kind) {
            (Some(_), _) | (None, Kind::Command) => String::new(),
            (None, Kind::Mcp) => words::line(Stand::Cancelled, first.mcp_words())
                .strip_prefix("Cancelled ")
                .map_or(String::new(), |rest| format!(" {base}{rest}{reset}")),
            (None, _) => format!(" {base}{}{reset}", first.name()),
        };
        let line = format!(
            "{}{CANCELLED_MARK}{reset}{} Cancelled{reset}{name}{CANCELLED_FOLLOW_UP}",
            palette.warning(),
            palette.hint(),
        );
        Some(cut(&line, cols))
    }

    /// Each call on a line of its own, as the full transcript heads it, with no
    /// header: its rows would only repeat them. In the default colour with only
    /// a command's words and the mark coloured, and never cut.
    pub(crate) fn expanded(&self, palette: Palette) -> Vec<String> {
        let paint = Paint {
            base: "",
            failure: "",
            reset: palette.reset(),
            commands: Some((&self.colours, palette)),
            links: false,
        };
        self.calls
            .iter()
            .filter(|call| !hidden(call, self.reviewing))
            .map(|call| call.heading(&paint, palette))
            .collect()
    }
}

impl Call {
    /// The call's own line in the full transcript: what its row leaves out --
    /// the whole path, the whole command, why it failed whatever came after.
    /// The whole answer is under the line.
    fn heading(&self, paint: &Paint<'_>, palette: Palette) -> String {
        let presentation = self.shown.presentation;
        let (mark, colour) = match &self.state {
            State::Cancelled => (CANCELLED_MARK, palette.warning()),
            state if state.failed() || *state == State::Denied => ("\u{25cf}", palette.warning()),
            _ => ("\u{25cf}", palette.succeeded()),
        };
        let whole = match self.target() {
            Some(target) if self.kind == Kind::Find => {
                format!(
                    "{} for {}",
                    presentation.default_target,
                    spelled(target, presentation)
                )
            }
            Some(target) => spelled(target, presentation),
            None => presentation.default_target.to_string(),
        };
        let mut row = Row::new(self, 0, Same::Alone);
        row.calls = 1;
        let mut said = match self.kind {
            Kind::Command if self.state != State::Pending => {
                format!("{} {}", row.label(), paint.command(&whole))
            }
            Kind::Command | Kind::Mcp | Kind::Skill | Kind::Load => row.text(paint, u16::MAX).body,
            _ => row
                .call_words(&Paint::PLAIN)
                .replacen(self.name(), &whole, 1),
        };
        if let State::Done(Some(changes)) = &self.state {
            said.push_str(&match (changes.added, changes.removed) {
                (added, removed) if added > 0 && removed > 0 => format!(" +{added} / -{removed}"),
                _ => counts(*changes),
            });
        }
        if self.state.failed() && (self.kind != Kind::Command || self.never_ran()) {
            if let Some(reason) = self.why() {
                said.push_str(&format!(": {reason}"));
            }
        }
        // At its length: a heading can be as long as its argument.
        [colour, mark, palette.reset(), " ", &said].concat()
    }
}

/// `2 tool calls · 2 commands · 2 denied`: what is left to say of a
/// group whose calls did nothing.
fn counted(calls: &[Call]) -> String {
    let count = |count: usize, one: &str, many: &str| match count {
        0 => String::new(),
        1 => format!(" \u{b7} 1 {one}"),
        count => format!(" \u{b7} {count} {many}"),
    };
    let of = |wanted: &[Kind]| {
        calls
            .iter()
            .filter(|call| wanted.contains(&call.kind))
            .count()
    };
    let ended = |state: State| calls.iter().filter(|call| call.state == state).count();
    let mut kinds = [
        (
            of(&[
                Kind::Read,
                Kind::Grep,
                Kind::Skill,
                Kind::SkillFile,
                Kind::Find,
                Kind::Load,
            ]),
            "read",
            "read",
        ),
        (of(&[Kind::List, Kind::Glob]), "list", "list"),
        (of(&[Kind::Write, Kind::Folder]), "write", "write"),
        (of(&[Kind::Edit]), "edit", "edit"),
        (of(&[Kind::Command]), "command", "commands"),
        (of(&[Kind::Mcp]), "MCP call", "MCP calls"),
    ];
    // Most first; a tie keeps this order.
    kinds.sort_by_key(|(count, _, _)| std::cmp::Reverse(*count));
    let total = calls.len();
    let mut out = format!("{total} tool call{}", if total == 1 { "" } else { "s" });
    for (number, one, many) in kinds {
        out.push_str(&count(number, one, many));
    }
    out.push_str(&count(ended(State::Denied), "denied", "denied"));
    out.push_str(&count(ended(State::Cancelled), "cancelled", "cancelled"));
    out
}

/// A call's argument as its row shows it -- the transcript's row and Ctrl-O's
/// heading -- by fx v0.0.16's rule for that row:
///
/// * a command is put on one line as fx puts it
///   (`projectRunCommandActivitySource`, `vercel-labs/fx@481104fd
///   src/core/tooling/tool_presentation.zig:256-311`): of its first
///   [`COMMAND_SOURCE_BYTES`], a carriage return or a line feed ends a line,
///   the spaces and tabs that open the next go with it, and one space stands
///   for the break once something came before it and something follows --
///   and where fx says nothing of a command it stopped reading with more left
///   to show, the row ends `...` (ledger `call-row-source-cut`);
///   then [`Spelling`] writes it at [`COMMAND_TARGET_BYTES`]
///   (`formatRunCommandDetailBounded`, `:432-447`, the row's text at
///   `src/core/app/app_callbacks.zig:544-549`);
/// * a file change's path (`write_file`, `edit_file`) is [`Spelling`]'s as
///   it is, at [`TARGET_BYTES`], as fx spells it (`fileMutationDisplayPath`,
///   `src/core/agent/runtime/tool_presentation.zig:736-753`);
/// * any other argument is [`Spelling`]'s as it is, whole. fx writes a
///   read's, a list's, a pattern's or a new folder's row with the argument as
///   it came, at any length -- the marks and the C1 controls to the terminal as
///   themselves, the other controls dropped, the row ended at its first line
///   break (`formatToolAction`, `src/core/app/app_agent_runtime.zig:1248-1310`,
///   `presentationLabelValue`, `src/core/tooling/tool_dispatch.zig:626-647`,
///   and `formatToolActionValue`, `:1340-1342`; `normalizeCanonicalStatus`,
///   `src/ui/transcript/tool_group_projection.zig:317-347`) -- which is not
///   safe to copy (ledger `call-row-raw-argument`); its length is, and Ctrl-O
///   shows the heading whole as fx's does (`formatExpandedChild`, `:786-787`:
///   an expanded row is never clipped).
///
/// Spaces around an argument stay, upstream's `Failed   missing.txt  :`
/// (`fx-read-failures-40x120-live`). Not fx's: a command's `cd . &&` and its
/// workspace root written `.` (`stripNoopCurrentDirectoryPrefix`,
/// `workspaceRootMatchesAt`), which this row never had.
///
/// Idempotent: what it writes holds no line break, nothing it would spell and
/// nothing past its bound -- so the channel spells the argument as it crosses
/// (`super::bridge`'s `made_inert`) and the row spells it again unchanged.
pub(crate) fn spelled(target: &str, presentation: Presentation) -> String {
    if presentation.activity == Activity::Command {
        return command_spelled(target, COMMAND_TARGET_BYTES, true);
    }
    if !names_a_changed_file(presentation) {
        return spelled_whole(target);
    }
    let mut spelling = Spelling::new(TARGET_BYTES);
    for character in target.chars() {
        if !spelling.push(character) {
            break;
        }
    }
    spelling.finish()
}

/// [`Spelling`]'s of `text`, unbounded, in one pass over it rather than a
/// token a character: [`Spelling::push`]'s token is
/// [`crate::tools::question::terminal_safe`]'s for every character but the
/// Arabic letter mark, so without one the whole text's `terminal_safe` is the
/// same text -- and `text` as it is when it holds nothing to spell, which is
/// what the channel hands a row (`super::bridge`'s `spelled_shown`).
fn spelled_whole(text: &str) -> String {
    if !text.contains('\u{061c}') {
        return crate::tools::question::terminal_safe(text).into_owned();
    }
    let mut spelling = Spelling::new(usize::MAX);
    for character in text.chars() {
        spelling.push(character);
    }
    spelling.finish()
}

/// Whether `presentation` is `write_file`'s or `edit_file`'s, whose path fx
/// spells at a file change's bound ([`TARGET_BYTES`]; `file_mutation_contract.
/// isToolName`, `src/core/tooling/file_mutation_contract.zig:487-490@481104fd`).
fn names_a_changed_file(presentation: Presentation) -> bool {
    [mutate::WRITE_FILE, mutate::EDIT_FILE]
        .iter()
        .any(|spec| spec.presentation() == presentation)
}

/// fx's status phrase for a call with this argument as the model wrote it,
/// or `None` when its status is the whole argument -- the text Ctrl-O looks in
/// for an argument the heading already shows (`argumentVisibleInToolHeading`,
/// `src/ui/full_transcript_screen.zig:6594-6619@481104fd`, reads the status
/// entry's own bytes, not the command the heading puts in its place).
///
/// A command's is its first [`COMMAND_STATUS_BYTES`] spelled -- and, as fx's,
/// with no `...` for a command read only in part, which the row's own spelling
/// has (ledger `call-row-source-cut`) -- so a command past them keeps its
/// argument row even where the heading shows it whole. A
/// command call with no command has an empty one, which holds nothing. Any
/// other call's status is its whole argument, which its row shows.
///
/// `shown` must be the **raw** call -- the tool's own decode of the model's
/// arguments, before the channel spells them (`super::bridge`'s
/// `spelled_shown`): a bound applied to the spelled text could fall inside an
/// escape's spelling, where fx's, on the raw command, falls before the whole
/// escape, and a value ending in `\` would be found where fx finds none.
pub(crate) fn status(shown: &Shown) -> Option<String> {
    (shown.presentation.activity == Activity::Command).then(|| {
        shown
            .target
            .as_deref()
            .map(|target| command_spelled(target, COMMAND_STATUS_BYTES, false))
            .unwrap_or_default()
    })
}

/// A command as [`spelled`] spells it, at `max` bytes -- and, with
/// `mark_unread`, ended `...` where it was read only in part.
///
/// The status is fx's phrase (but for the unported `cd . &&` and workspace-root
/// `.`, `docs/parity.md:238`): it says nothing of a command fx stopped reading
/// (`tool_presentation.zig:441-445@481104fd` marks only what its encoder cuts),
/// and a marker there would put in a `.` fx's has not and hide `cwd: .`.
fn command_spelled(target: &str, max: usize, mark_unread: bool) -> String {
    let mut spelling = Spelling::new(max);
    let mut line_break = false;
    let mut written = false;
    for (at, character) in target.char_indices() {
        if at >= COMMAND_SOURCE_BYTES {
            // fx stops reading here and says nothing of what it left
            // (`tool_presentation.zig:268`, its marker only the encoder's,
            // `:445`): a row that hides its own tail without a word is not
            // safe to copy, so the row is marked cut when anything it would
            // show is left (ledger `call-row-source-cut`).
            if target[at..]
                .chars()
                .any(|left| !matches!(left, ' ' | '\t' | '\r' | '\n'))
            {
                spelling.cut |= mark_unread;
            }
            break;
        }
        match character {
            '\r' | '\n' => {
                line_break = true;
                continue;
            }
            ' ' | '\t' if line_break => continue,
            _ => {}
        }
        if std::mem::take(&mut line_break) && written && !spelling.token(" ") {
            break;
        }
        let kept = if at + character.len_utf8() > COMMAND_SOURCE_BYTES {
            // fx reads the command's first bytes, so a character the bound
            // splits is read in part; no part is a character, and each of its
            // bytes is `\xNN` (`terminalSafeToken`, `text_utils.zig:652-657`).
            // The rest of it is left unread, so the row is marked cut too.
            let mut bytes = [0u8; 4];
            character.encode_utf8(&mut bytes);
            spelling.cut |= mark_unread;
            bytes[..COMMAND_SOURCE_BYTES - at]
                .iter()
                .all(|byte| spelling.token(&format!("\\x{byte:02x}")))
        } else {
            spelling.push(character)
        };
        if !kept {
            break;
        }
        written = true;
    }
    spelling.finish()
}

/// A failure's reason as the row shows it, as fx's `encodeTerminalSafeInline`
/// writes it (`src/core/shared/text_utils.zig:397-417@481104fd`, for the row
/// at `failureStatusDetail`, `src/core/agent/runtime/tool_presentation.zig:
/// 1445-1493`): every run of ASCII white space -- a space, `\t` to `\r` --
/// one space and none at either end, then [`Spelling`]'s at [`REASON_BYTES`].
/// A reason can quote the argument, so it is spelled as the argument is.
///
/// Idempotent, as [`spelled`] is: the channel spells a reason as it crosses
/// (`super::bridge`'s `made_inert`) and the row spells it again unchanged.
pub(crate) fn flattened(reason: &str) -> String {
    let mut spelling = Spelling::new(REASON_BYTES);
    let mut space = false;
    for character in reason.chars() {
        if character == ' ' || ('\t'..='\r').contains(&character) {
            space = !spelling.out.is_empty();
            continue;
        }
        if std::mem::take(&mut space) && !spelling.token(" ") {
            break;
        }
        if !spelling.push(character) {
            break;
        }
    }
    spelling.finish()
}

/// Text as fx's `encodeTerminalSafe` writes it, bounded as it bounds it
/// (`src/core/shared/text_utils.zig:353-390@481104fd`).
///
/// Each character is its `terminalSafeToken` (`:643-667`) -- a C0 control or
/// `DEL` `\xNN`, a C1 control or a mark `isNonPrintingCodepoint` names
/// (`:703-709`) `\u{NNNN}`, anything else itself -- which is
/// [`crate::tools::question::terminal_safe`]; and the Arabic letter mark
/// (`U+061C`), which fx writes as itself, is `\u{061c}` too: it reorders the
/// row around it as the marks fx names do (`approval_view`'s `reorders`, the
/// full transcript's `detail_spelled`).
///
/// The bound is on what is written, never on what is read: once a token would
/// take the text past `max` bytes, it is cut back to the last whole token that
/// leaves room for [`CUT`], so no cut falls inside an escape.
struct Spelling {
    out: String,
    max: usize,
    /// The length of the text up to the last whole token that leaves room
    /// for the marker.
    kept: usize,
    cut: bool,
}

impl Spelling {
    fn new(max: usize) -> Self {
        Self {
            out: String::new(),
            max,
            kept: 0,
            cut: false,
        }
    }

    /// Writes `character`'s token, or answers `false` once it does not fit.
    fn push(&mut self, character: char) -> bool {
        if character == '\u{061c}' {
            return self.token("\\u{061c}");
        }
        let mut bytes = [0u8; 4];
        let token = crate::tools::question::terminal_safe(character.encode_utf8(&mut bytes));
        self.token(&token)
    }

    /// Writes one token whole, or answers `false` once it does not fit.
    fn token(&mut self, token: &str) -> bool {
        if self.out.len() + token.len() > self.max {
            self.cut = true;
            return false;
        }
        self.out.push_str(token);
        if self.out.len() + CUT.len().min(self.max) <= self.max {
            self.kept = self.out.len();
        }
        true
    }

    fn finish(mut self) -> String {
        if self.cut {
            self.out.truncate(self.kept);
            self.out.push_str(&CUT[..CUT.len().min(self.max)]);
        }
        self.out
    }
}

/// An MCP call's failure reason as the row shows it. Its words can be the
/// server's own (an `isError` result's text), so it is spelled as every text
/// a server supplies is: upstream's `encodeTerminalSafeInline`
/// (`vercel-labs/fx@481104fd src/core/shared/text_utils.zig:397-417`), ASCII
/// white space flattened to one space and then [`crate::mcp::terminal_safe`]'s
/// tokens -- every other control and every invisible or bidirectional code
/// point written out rather than dropped, and the length bounded. Since fx
/// v0.0.16 such a row carries its reason, where a command's row did not
/// (`fx-p5-mcp-live-40x120-failed` row 25).
///
/// The reason has already crossed the channel spelled as [`flattened`]
/// spells every call's (`super::bridge`'s `made_inert`), which leaves raw
/// some of what this names (U+FE0F, U+00AD, ...): so the bound is
/// [`crate::mcp::terminal_safe_respelled`]'s, which keeps each escape the
/// channel wrote whole and cuts between tokens, and the row is what one pass
/// over the server's words makes of them.
fn server_spelled(reason: &str) -> String {
    let words: Vec<&str> = reason
        .split([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
        .filter(|word| !word.is_empty())
        .collect();
    crate::mcp::terminal_safe_respelled(&words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tools::mcp::{CAPABILITY_SEARCH, MCP_SELECT_TOOL};
    use crate::tools::mutate::{CREATE_FOLDER, EDIT_FILE, WRITE_FILE};
    use crate::tools::question::ASK_USER_QUESTION;
    use crate::tools::ToolSpec;
    use crate::tools::{read, terminal};
    use serde_json::json;

    const DARK: Palette = Palette { mode: Mode::Dark };
    const LIGHT: Palette = Palette { mode: Mode::Light };

    /// Upstream's grayscale greys, written out rather than read off the
    /// palette, so a palette that drifted is caught here rather than agreed
    /// with.
    const HINT: &str = "\u{1b}[38;5;255m";
    const TEXT: &str = "\u{1b}[38;5;245m";
    const WORD: &str = "\u{1b}[38;5;252m";
    const RESET: &str = "\u{1b}[0m";
    const FG_OFF: &str = "\u{1b}[39m";

    fn shown(spec: &ToolSpec, input: serde_json::Value) -> Shown {
        spec.shown(&input)
    }

    fn command(text: &str) -> Shown {
        shown(
            &terminal::TERMINAL,
            json!({"action": "exec", "command": text}),
        )
    }

    fn reads(path: &str) -> Shown {
        shown(&read::READ_FILE, json!({ "path": path }))
    }

    fn reads_lines(path: &str, first: u64, count: Option<u64>) -> Shown {
        let mut input = json!({"path": path, "start_line": first});
        if let Some(count) = count {
            input["line_count"] = json!(count);
        }
        shown(&read::READ_FILE, input)
    }

    fn greps(pattern: &str) -> Shown {
        shown(&read::GREP_FILES, json!({ "pattern": pattern }))
    }

    fn greps_in(pattern: &str, folder: &str) -> Shown {
        shown(
            &read::GREP_FILES,
            json!({"pattern": pattern, "path": folder}),
        )
    }

    fn globs(pattern: &str) -> Shown {
        shown(&read::GLOB_FILES, json!({ "pattern": pattern }))
    }

    fn edits(path: &str) -> Shown {
        shown(
            &EDIT_FILE,
            json!({"path": path, "old_string": "a", "new_string": "b"}),
        )
    }

    fn writes(path: &str) -> Shown {
        shown(&WRITE_FILE, json!({"path": path, "content": "x"}))
    }

    /// A call of an MCP server's own tool, as the runtime shows it.
    fn mcp_call(name: &str) -> Shown {
        mcp::shown(name)
    }

    fn finds(query: &str) -> Shown {
        shown(&CAPABILITY_SEARCH, json!({ "query": query }))
    }

    fn ended(ok: bool, outcome: Outcome, reason: &str) -> Finished {
        Finished {
            ok,
            outcome,
            reason: Some(reason.to_string()).filter(|reason| !reason.is_empty()),
            ..Finished::default()
        }
    }

    fn done() -> Finished {
        ended(true, Outcome::Finished, "")
    }

    fn changed(added: usize, removed: usize) -> Finished {
        Finished {
            changes: Some(LineChanges { added, removed }),
            ..done()
        }
    }

    /// A group as one of these cases builds it, call by call.
    #[derive(Default)]
    struct Calls {
        group: ToolGroup,
        count: usize,
    }

    impl Calls {
        fn running(mut self, shown: Shown) -> Self {
            self.count += 1;
            self.group.start(self.count.to_string(), shown);
            self
        }

        fn writing(mut self, shown: Shown) -> Self {
            self.count += 1;
            self.group.prepare(self.count.to_string(), shown);
            self
        }

        /// The latest call ends.
        fn ends(mut self, finished: Finished) -> Self {
            let id = self.count.to_string();
            assert!(self.group.finish(&id, finished).is_some());
            self
        }

        /// A call that came and went.
        fn call(self, shown: Shown, finished: Finished) -> Self {
            self.running(shown).ends(finished)
        }

        fn did(self, shown: Shown) -> Self {
            self.call(shown, done())
        }

        fn ran(self, text: &str) -> Self {
            self.call(command(text), ended(true, Outcome::Exited(0), ""))
        }

        fn exited(self, text: &str, code: i32, reason: &str) -> Self {
            self.call(command(text), ended(true, Outcome::Exited(code), reason))
        }

        fn failed(self, shown: Shown, reason: &str) -> Self {
            self.call(shown, ended(false, Outcome::Finished, reason))
        }

        fn denied(self, shown: Shown) -> Self {
            self.call(shown, ended(false, Outcome::Denied, "no"))
        }

        fn stopped(mut self) -> Self {
            self.group.cancel_running();
            self.closed()
        }

        /// Everybody has seen the group as it is now.
        fn painted(mut self) -> Self {
            self.group.redraw(DARK, &[]);
            self
        }

        fn closed(mut self) -> Self {
            self.group.close(false);
            self
        }

        fn turn_over(mut self) -> Self {
            self.group.close(true);
            self
        }

        fn collapsed(mut self) -> Self {
            self.group.set_collapsed(true);
            self
        }

        fn at(mut self, cols: u16) -> Self {
            self.group.set_cols(cols);
            self
        }

        fn text(&self) -> String {
            text(&self.group)
        }

        fn header(&self) -> String {
            self.text().lines().next().unwrap_or_default().to_string()
        }
    }

    fn calls() -> Calls {
        Calls::default()
    }

    /// The rows as they are painted.
    fn painted(group: &ToolGroup, palette: Palette) -> Vec<String> {
        group
            .lines(palette)
            .into_iter()
            .map(|line| line.text)
            .collect()
    }

    /// The rows with every colour and link taken off, which is what the shape
    /// of the block is about; the colours have cases of their own.
    fn plain(group: &ToolGroup) -> Vec<String> {
        painted(group, DARK).iter().map(|row| strip(row)).collect()
    }

    fn text(group: &ToolGroup) -> String {
        plain(group).join("\n").trim_end_matches('\n').to_string()
    }

    fn strip(row: &str) -> String {
        let mut out = String::new();
        let mut rest = row;
        while let Some(at) = rest.find('\u{1b}') {
            out.push_str(&rest[..at]);
            let tail = &rest[at..];
            let len = hyperlink::link_at(tail)
                .map(|(len, _)| len)
                .or_else(|| super::super::pacer::escape_at(tail))
                .unwrap_or(tail.len());
            rest = &tail[len..];
        }
        out.push_str(rest);
        out
    }

    // -- fx v0.0.21's own screens --------------------------------------------

    #[test]
    fn a_turn_of_many_tools_reads_as_fxs_does_at_each_moment() {
        // `fx-toolrows-40x120-*`, v0.0.21: written, half run, over.
        let both = "sleep 1; echo one";
        let group = calls()
            .writing(reads("a.txt"))
            .writing(reads("b.txt"))
            .writing(reads("missing.txt"));
        assert_eq!(
            group.text(),
            "\u{25cf} Preparing to read a.txt, b.txt, missing.txt"
        );
        let group = calls()
            .did(reads("a.txt"))
            .did(reads("b.txt"))
            .failed(reads("missing.txt"), "Path not found: missing.txt")
            .running(command(both))
            .writing(command("echo two; exit 3"));
        assert_eq!(
            group.text(),
            "\u{25cf} Read files, running a command \u{b7} preparing 1 call\n\
             \u{251c} Read a.txt, b.txt\n\
             \u{251c} Couldn't read missing.txt\n\
             \u{2514} Running sleep, echo"
        );
        let group = calls()
            .did(reads("a.txt"))
            .did(reads("b.txt"))
            .failed(reads("missing.txt"), "Path not found: missing.txt")
            .ran(both)
            .exited("echo two; exit 3", 3, "two")
            .call(edits("a.txt"), changed(1, 1))
            .call(writes("c.txt"), changed(2, 0))
            .failed(edits("b.txt"), "text not found")
            .turn_over();
        assert_eq!(
            group.text(),
            "\u{25cf} Edited files, ran commands, read files \u{2717}\n\
             \u{251c} Read a.txt, b.txt\n\
             \u{251c} Couldn't read missing.txt\n\
             \u{251c} Ran sleep, echo\n\
             \u{251c} Exited 3 echo \u{b7} two\n\
             \u{251c} Edited a.txt +1/-1\n\
             \u{251c} Wrote c.txt +2\n\
             \u{2514} Couldn't edit b.txt \u{b7} text not found"
        );
    }

    #[test]
    fn a_groups_mark_text_and_command_words_have_fxs_greys() {
        // The mark in the hint grey, the rest of the header and every row in
        // the statusline grey, and a command's words lifted to 252 inside it.
        let rows = painted(&calls().did(reads("a.txt")).ran("ls").closed().group, DARK);
        assert_eq!(
            rows[0],
            format!("{HINT}\u{25cf}{RESET} {TEXT}Ran a command, read a file \u{2713}{RESET}")
        );
        assert_eq!(rows[1], format!("{TEXT}\u{251c} Read a.txt{RESET}"));
        assert!(
            rows[2].starts_with(&format!("{TEXT}\u{2514} Ran "))
                && rows[2].contains(&format!("{WORD}ls{FG_OFF}")),
            "{:?}",
            rows[2]
        );
        // What failed is said in the failure's grey, which a light screen
        // tells from the row's.
        let failed = calls()
            .did(reads("a.txt"))
            .failed(reads("b.txt"), "")
            .closed();
        let row = &painted(&failed.group, LIGHT)[2];
        assert!(
            row.contains(&format!("{}Couldn't read b.txt", LIGHT.dim())),
            "{row:?}"
        );
    }

    // -- the header ----------------------------------------------------------

    #[test]
    fn a_header_puts_edits_first_then_the_most_work_and_names_three_kinds() {
        let group = calls()
            .call(edits("src/main.rs"), changed(1, 1))
            .did(greps("alpha"))
            .did(greps("beta"))
            .did(greps("gamma"))
            .did(reads("x.rs"))
            .did(reads("y.rs"))
            .ran("cargo build")
            .did(mcp_call("mcp_web_echo"))
            .closed();
        // The command is among what the header leaves out, so its mark goes
        // with it.
        assert_eq!(
            group.header(),
            "\u{25cf} Edited a file, searched, read files, and more"
        );
        for (group, header) in [
            (
                calls().did(reads("a")).ran("ls"),
                "Ran a command, read a file \u{2713}",
            ),
            (
                calls().did(reads("a")).did(reads("b")).ran("ls"),
                "Read files, ran a command \u{2713}",
            ),
            // One file read twice is one file.
            (
                calls().did(reads("a")).did(greps("x")).did(reads("a")),
                "Read a file, searched",
            ),
            (
                calls().call(writes("a"), changed(1, 0)).did(reads("a")),
                "Wrote a file, read a file",
            ),
            (
                calls()
                    .call(writes("a"), changed(1, 0))
                    .call(edits("b"), changed(1, 0)),
                "Edited files",
            ),
            (
                calls()
                    .did(finds("echo"))
                    .did(shown(&MCP_SELECT_TOOL, json!({"name": "mcp_web_echo"})))
                    .did(mcp_call("mcp_web_echo")),
                "Used an MCP tool, loaded a tool, searched skills and tools",
            ),
            (
                calls()
                    .did(shown(&CREATE_FOLDER, json!({"path": "src/new"})))
                    .did(shown(&read::LIST_FILES, json!({"path": "src"}))),
                "Searched, created a folder",
            ),
        ] {
            assert_eq!(group.closed().header(), format!("\u{25cf} {header}"));
        }
    }

    #[test]
    fn a_header_says_what_runs_now() {
        assert_eq!(
            calls()
                .did(reads("a"))
                .did(reads("b"))
                .running(command("ls"))
                .header(),
            "\u{25cf} Read files, running a command"
        );
        assert_eq!(
            calls()
                .ran("pwd; ls")
                .did(reads("a"))
                .running(command("cat x | wc"))
                .header(),
            "\u{25cf} Ran commands, read a file"
        );
        assert_eq!(
            calls().did(reads("a")).running(edits("b")).header(),
            "\u{25cf} Editing a file, read a file"
        );
        assert_eq!(
            calls().did(reads("a")).running(writes("b")).header(),
            "\u{25cf} Writing a file, read a file"
        );
    }

    #[test]
    fn a_header_counts_the_failed_commands_its_mark_does_not_say() {
        let three = |codes: [i32; 3]| {
            calls()
                .exited("sh fast.sh", codes[0], "")
                .exited("sh middle.sh", codes[1], "")
                .exited("sh last.sh", codes[2], "")
                .closed()
                .header()
        };
        assert_eq!(
            three([0, 1, 0]),
            "\u{25cf} Ran commands \u{2713} \u{b7} 1 failed"
        );
        assert_eq!(three([0, 0, 1]), "\u{25cf} Ran commands \u{2717}");
        assert_eq!(
            three([0, 1, 1]),
            "\u{25cf} Ran commands \u{2717} \u{b7} 2 failed"
        );
        // One that runs now has the last word, and says nothing yet.
        for collapsed in [false, true] {
            let mut group = calls().exited("sh a.sh", 1, "").running(command("sh b.sh"));
            group.group.set_collapsed(collapsed);
            assert!(
                group.header().ends_with(" \u{b7} 1 failed"),
                "{}",
                group.header()
            );
        }
        // One the tool refused to run is no command that failed; collapsed,
        // the header counts what no row says.
        let group = calls()
            .exited("sh a.sh", 1, "")
            .failed(command("sh b.sh"), "no such session")
            .turn_over();
        assert!(
            group.header().ends_with(" \u{b7} 1 failed"),
            "{}",
            group.header()
        );
        let group = group.collapsed();
        assert!(
            group.header().ends_with(" \u{b7} 2 failed"),
            "{}",
            group.header()
        );
    }

    #[test]
    fn a_command_still_running_does_not_hide_how_the_last_one_ended() {
        // Two commands run at once, and the later one ended first.
        let mut group = calls()
            .running(command("grep snapshot"))
            .ran("make")
            .closed();
        group.count += 1;
        group.group.start("3".into(), command("make test"));
        assert!(group
            .group
            .finish("3", ended(true, Outcome::Exited(7), ""))
            .is_some());
        assert_eq!(group.header(), "\u{25cf} Ran commands \u{2717}");
        // And none that ended well is marked while one still runs.
        let group = calls()
            .running(command("grep snapshot"))
            .ran("make")
            .closed();
        assert!(!group.text().contains('\u{2713}'), "{}", group.text());
    }

    #[test]
    fn a_mark_shows_only_beside_the_commands_it_is_for() {
        let group = || {
            calls()
                .call(edits("src/main.rs"), changed(1, 1))
                .exited("make", 2, "")
                .closed()
        };
        assert_eq!(
            group().header(),
            "\u{25cf} Edited a file, ran a command \u{2717}"
        );
        // Cut to the edit, the header says that a call failed, not that the
        // edit did.
        assert_eq!(
            group().at(30).header(),
            "\u{25cf} Edited a file \u{2026} \u{b7} 1 failed"
        );
    }

    #[test]
    fn a_group_that_did_nothing_counts_its_calls() {
        let group = calls()
            .running(command("sleep 71"))
            .running(command("sleep 72"))
            .running(command("sleep 73"))
            .stopped();
        assert_eq!(
            group.text(),
            "\u{25cf} 3 tool calls \u{b7} 3 commands \u{b7} 3 cancelled\n\
             \u{251c} Cancelled sleep 71\n\
             \u{251c} Cancelled sleep 72\n\
             \u{2514} Cancelled sleep 73\n\
             \n\
             \u{25aa} Cancelled \u{b7} What can xfx do differently?"
        );
        assert_eq!(
            calls()
                .denied(writes("c.txt"))
                .denied(command("ls"))
                .closed()
                .text(),
            "\u{25cf} 2 tool calls \u{b7} 1 write \u{b7} 1 command \u{b7} 2 denied\n\
             \u{251c} Denied c.txt\n\
             \u{2514} Denied ls"
        );
        assert_eq!(
            calls()
                .failed(reads("a"), "")
                .failed(greps("b"), "")
                .closed()
                .header(),
            "\u{25cf} 2 calls failed"
        );
    }

    #[test]
    fn a_header_too_wide_for_the_screen_drops_its_last_parts_first() {
        let group = || {
            calls()
                .did(reads("a.rs"))
                .did(greps("retry"))
                .did(reads("b.rs"))
                .did(reads("a.rs"))
                .did(globs("*.rs"))
                .did(greps("backoff"))
                .did(reads("c.rs"))
                .ran("git status")
                .closed()
        };
        assert_eq!(
            group().text(),
            "\u{25cf} Read files, searched, ran a command \u{2713}\n\
             \u{251c} Read b.rs, a.rs, c.rs\n\
             \u{251c} Searched retry, backoff\n\
             \u{251c} Matched *.rs\n\
             \u{2514} Ran git status"
        );
        assert_eq!(
            group().at(28).header(),
            "\u{25cf} Read files, searched \u{2026}"
        );
        // A row of names keeps the newest and counts the ones left out.
        assert_eq!(
            group().at(20).text().lines().nth(1),
            Some("\u{251c} Read +2, c.rs")
        );
        for cols in 1..60 {
            for row in painted(&group().at(cols).group, DARK) {
                assert!(wrap::width(&row) <= cols, "{cols}: {row:?}");
            }
        }
    }

    // -- one row, and the rows that share one --------------------------------

    #[test]
    fn a_group_of_one_row_is_that_row() {
        for (group, row) in [
            (calls().did(reads("src/a.txt")), "Read a.txt"),
            (
                calls().did(reads("a.txt")).did(reads("b.txt")),
                "Read a.txt, b.txt",
            ),
            (calls().ran("printf one"), "Ran printf one \u{2713}"),
            (
                calls().ran("printf one").ran("printf two"),
                "Ran printf \u{b7} 2 calls \u{2713}",
            ),
            (
                calls().exited("sh check.sh", 1, "boom"),
                "Exited 1 sh check.sh \u{b7} boom",
            ),
            (
                calls().call(command("sleep 5"), ended(false, Outcome::TimedOut, "")),
                "Timed out sleep 5",
            ),
            (
                calls().call(command("yes"), ended(true, Outcome::Signalled(9), "")),
                "Signaled 9 yes",
            ),
            (
                calls().call(edits("src/main.rs"), changed(4, 2)),
                "Edited main.rs +4/-2",
            ),
            (
                calls().did(greps("a")).did(greps("A")).did(greps("b")),
                "Searched a, A, b",
            ),
            (calls().denied(writes("d/c.txt")), "Denied c.txt"),
            (
                calls().failed(reads("gone.txt"), "Path not found"),
                "Couldn't read gone.txt",
            ),
            (
                calls().did(shown(&CREATE_FOLDER, json!({"path": "src/new"}))),
                "Created src/new",
            ),
        ] {
            assert_eq!(group.closed().text(), format!("\u{25cf} {row}"));
        }
    }

    #[test]
    fn commands_one_after_the_other_share_a_row_and_a_failure_keeps_its_own() {
        let group = calls()
            .did(reads_lines("src/a.rs", 15, Some(186)))
            .ran("rg -n retry src")
            .ran("sed -n 1,40p src/a.rs")
            .ran("rg -n backoff src")
            .exited("rg -n missing src", 1, "")
            .ran("nl -ba src/b.rs")
            .closed();
        // rg ran again after sed, so it is the newest step.
        assert_eq!(
            group.text(),
            "\u{25cf} Ran commands, read a file \u{2713} \u{b7} 1 failed\n\
             \u{251c} Read a.rs L15-200\n\
             \u{251c} Ran sed, rg \u{b7} 3 calls\n\
             \u{251c} Exited 1 rg -n missing src\n\
             \u{2514} Ran nl -ba src/b.rs"
        );
    }

    #[test]
    fn a_row_of_commands_keeps_its_newest_steps_and_counts_the_older_ones() {
        let group = || {
            calls()
                .ran("echo a")
                .ran("cat notes.md")
                .ran("git status")
                .ran("sed -n 1p notes.md")
                .running(command("python3 run.py"))
        };
        assert_eq!(
            group().text(),
            "\u{25cf} Running +2, git status, sed, python3 run.py \u{b7} 5 calls"
        );
        assert_eq!(
            group().at(30).text(),
            "\u{25cf} Running +4, pytho\u{2026} \u{b7} 5 calls"
        );
    }

    #[test]
    fn a_command_run_again_shares_its_row_and_keeps_its_failures() {
        assert_eq!(
            calls()
                .exited("sh test.sh", 1, "timed out")
                .exited("sh test.sh", 1, "timed out")
                .ran("sh test.sh")
                .closed()
                .text(),
            "\u{25cf} Ran sh test.sh \u{d7}3 \u{b7} passed on the 3rd run \u{2713}"
        );
        assert_eq!(
            calls()
                .exited("sh test.sh", 1, "timed out")
                .exited("sh test.sh", 1, "FAIL quits on click")
                .closed()
                .text(),
            "\u{25cf} Exited 1 sh test.sh \u{d7}2 \u{b7} FAIL quits on click"
        );
        assert_eq!(
            calls().ran("make").ran("make").closed().text(),
            "\u{25cf} Ran make \u{d7}2 \u{2713}"
        );
        // Its count stays when the command is cut.
        let long = "sh check-every-release-note-for-its-links-and-names.sh";
        let group = calls()
            .exited(long, 1, "")
            .ran(long)
            .did(reads("a"))
            .closed()
            .at(60);
        let row = &painted(&group.group, DARK)[1];
        assert!(
            strip(row).ends_with("\u{2026} \u{d7}2 \u{b7} passed on the 2nd run"),
            "{row:?}"
        );
        assert!(
            row.contains(&format!("\u{2026}{RESET}{TEXT} \u{d7}2")),
            "{row:?}"
        );
        assert!(wrap::width(row) <= 60);
    }

    #[test]
    fn a_command_run_again_after_other_work_joins_its_first_row() {
        assert_eq!(
            calls()
                .ran("sh build.sh")
                .ran("sh lint.sh")
                .did(reads("a"))
                .ran("sh build.sh")
                .closed()
                .text(),
            "\u{25cf} Ran commands, read a file \u{2713}\n\
             \u{251c} Ran sh build.sh, sh lint.sh \u{b7} 2 calls\n\
             \u{251c} Read a\n\
             \u{2514} Ran sh build.sh"
        );
        let before = || calls().ran("sh check.sh").did(reads("a.txt"));
        let rows = |group: Calls| group.text().lines().skip(1).collect::<Vec<_>>().join("\n");
        assert_eq!(
            rows(before().writing(command("sh check.sh"))),
            "\u{251c} Writing a command: sh check.sh \u{b7} 1 completed\n\u{2514} Read a.txt"
        );
        assert_eq!(
            rows(before().running(command("sh check.sh"))),
            "\u{251c} Running sh check.sh \u{b7} 2 calls\n\u{2514} Read a.txt"
        );
        assert_eq!(
            rows(before().ran("sh check.sh").closed()),
            "\u{251c} Ran sh check.sh \u{b7} 2 calls\n\u{2514} Read a.txt"
        );
        // One that failed keeps a row, with why.
        assert_eq!(
            rows(before().exited("sh check.sh", 1, "missing file").closed()),
            "\u{251c} Ran sh check.sh\n\u{251c} Read a.txt\n\u{2514} Exited 1 sh check.sh \u{b7} missing file"
        );
    }

    #[test]
    fn a_row_said_again_in_its_group_joins_the_first_and_counts_its_calls() {
        let before = || {
            calls()
                .ran("grep -n x a.log")
                .ran("sed -n 1,9p a.log")
                .ran("grep -n y b.ts")
                .did(reads("b.ts"))
        };
        assert_eq!(
            before()
                .running(command("sed -n 2p c.ts; grep -c z c.ts"))
                .text()
                .lines()
                .nth(1),
            Some("\u{251c} Running sed, grep \u{b7} 4 calls")
        );
        assert_eq!(
            before()
                .ran("sed -n 2p c.ts; grep -c z c.ts")
                .exited("sed -n 3p d.ts; grep -c z d.ts", 1, "")
                .closed()
                .text(),
            "\u{25cf} Ran commands, read a file \u{2717}\n\
             \u{251c} Ran sed, grep \u{b7} 4 calls\n\
             \u{251c} Read b.ts\n\
             \u{2514} Exited 1 sed, grep"
        );
    }

    #[test]
    fn a_row_somebody_saw_keeps_its_place_until_the_group_closes() {
        let group = calls()
            .ran("sh check.sh")
            .did(reads("a.txt"))
            .running(command("sh lint.sh"))
            .painted()
            .ends(ended(true, Outcome::Exited(0), ""))
            .did(reads("b.txt"));
        let open = group.painted().text();
        assert_eq!(open.lines().count(), 4, "{open}");
        // The open group's last command row still reads as running: another
        // command can join it, and the mark would go away again.
        assert!(!open.contains('\u{2713}'), "{open}");
    }

    #[test]
    fn reads_name_each_file_once_and_a_file_read_in_parts_says_so() {
        for (group, row) in [
            (calls().did(reads_lines("a.rs", 15, None)), "Read a.rs L15+"),
            (
                calls().did(reads_lines("a.rs", 1, Some(200))),
                "Read a.rs L1-200",
            ),
            (
                calls()
                    .did(reads_lines("a.rs", 1, Some(40)))
                    .did(reads_lines("a.rs", 41, Some(40)))
                    .did(reads_lines("a.rs", 81, Some(40))),
                "Read a.rs \u{b7} 3 parts",
            ),
            // Whatever numbers the model sends.
            (
                calls().did(reads_lines("a.rs", u64::MAX - 1, Some(u64::MAX))),
                "Read a.rs L18446744073709551614-18446744073709551615",
            ),
            (
                calls()
                    .did(reads("one/a.rs"))
                    .did(reads("two/a.rs"))
                    .did(reads("one/a.rs")),
                "Read a.rs, a.rs",
            ),
        ] {
            assert_eq!(group.closed().text(), format!("\u{25cf} {row}"));
        }
    }

    #[test]
    fn searches_of_one_tool_share_a_row_and_one_pattern_names_its_folders() {
        assert_eq!(
            calls()
                .did(greps_in("P0", "/w/reviews"))
                .did(greps_in("P0", "/w/docs/"))
                .did(globs("*triage*"))
                .closed()
                .text(),
            "\u{25cf} Searched\n\
             \u{251c} Searched P0 in reviews, docs\n\
             \u{2514} Matched *triage*"
        );
        assert_eq!(
            calls()
                .did(greps_in("P0", "/w/a"))
                .did(greps_in("P0", "/w/a"))
                .closed()
                .text(),
            "\u{25cf} Searched P0 \u{d7}2"
        );
        for (folders, names) in [
            (&["/w/reviews", "/w/docs"][..], "reviews, docs"),
            (&["/w", "/w/docs"], "w, docs"),
            (&["", "src"], "., src"),
            (&["/r/a/x", "/r/b/y"], "a/x, b/y"),
            (&["/r/a", "/r/b", "/r/c", "/r/d", "/r/e"], "+2, c, d, e"),
        ] {
            assert_eq!(folder_names(folders), names);
        }
        // A path the model wrote never reaches the terminal as controls.
        let hostile = folder_names(&["/w/a\u{1b}]0;owned\u{7}", "/w/b"]);
        assert!(!hostile.chars().any(char::is_control), "{hostile:?}");
    }

    #[test]
    fn changes_of_one_file_share_a_row_with_their_lines_added_up() {
        let group = calls()
            .call(edits("/w/src/main.rs"), changed(4, 2))
            .call(writes("/w/notes.md"), changed(7, 0))
            .call(edits("/w/src/main.rs"), changed(1, 1))
            .failed(edits("/w/src/app.rs"), "text not found")
            .closed();
        assert_eq!(
            group.text(),
            "\u{25cf} Edited files\n\
             \u{251c} Edited main.rs +5/-3 \u{b7} 2 edits\n\
             \u{251c} Wrote notes.md +7\n\
             \u{2514} Couldn't edit app.rs \u{b7} text not found"
        );
        // However the calls named it, and by the file the tool resolved.
        let named = |path: &str, file: &str, finished: Finished| {
            (
                edits(path),
                Finished {
                    file: Some(file.to_string()),
                    ..finished
                },
            )
        };
        let mut group = calls();
        for (shown, finished) in [
            named("src/a.rs", "/w/src/a.rs", changed(1, 0)),
            named("./src//a.rs", "/w/src/a.rs", changed(1, 0)),
            named("/link/a.rs", "/w/src/a.rs", changed(1, 0)),
        ] {
            group = group.call(shown, finished);
        }
        assert_eq!(
            group.closed().text(),
            "\u{25cf} Edited a.rs +3 \u{b7} 3 edits"
        );
        for (group, row) in [
            (
                calls()
                    .call(writes("a"), changed(4, 0))
                    .call(edits("a"), changed(1, 1)),
                "Edited a +5/-1 \u{b7} 2 changes",
            ),
            (
                calls()
                    .call(writes("a"), changed(4, 0))
                    .call(writes("a"), changed(1, 1)),
                "Wrote a +5/-1 \u{b7} 2 writes",
            ),
        ] {
            assert_eq!(group.closed().text(), format!("\u{25cf} {row}"));
        }
        // Two files of one name are two.
        assert_eq!(
            calls()
                .call(edits("a/x.rs"), changed(1, 0))
                .call(edits("b/x.rs"), changed(2, 0))
                .closed()
                .text(),
            "\u{25cf} Edited files\n\u{251c} Edited x.rs +1\n\u{2514} Edited x.rs +2"
        );
    }

    #[test]
    fn a_change_in_progress_uses_its_files_row_and_keeps_the_lines_so_far() {
        let before = || calls().call(edits("src/main.ts"), changed(4, 2));
        for (group, row) in [
            (
                before().writing(edits("./src/main.ts")),
                "Writing an edit for main.ts +4/-2",
            ),
            (
                before().running(edits("./src/main.ts")),
                "Editing main.ts +4/-2 \u{b7} 2 edits",
            ),
            (
                before().call(edits("./src/main.ts"), changed(2, 1)),
                "Edited main.ts +6/-3 \u{b7} 2 edits",
            ),
        ] {
            assert_eq!(group.text(), format!("\u{25cf} {row}"));
        }
        // A refused or a stopped one keeps its own row.
        assert_eq!(
            before().denied(edits("src/main.ts")).closed().text(),
            "\u{25cf} Edited a file \u{b7} 1 denied\n\
             \u{251c} Edited main.ts +4/-2\n\
             \u{2514} Denied main.ts"
        );
    }

    #[test]
    fn a_change_that_changed_nothing_is_the_tools_own_sentence() {
        // `fx-toolgroup-noop-40x120-end`: no verb, since the verb would claim
        // a change, and no failure.
        let unchanged = ended(true, Outcome::Unchanged, "");
        assert_eq!(
            calls()
                .did(reads("b.txt"))
                .call(writes("d/b.txt"), unchanged)
                .closed()
                .text(),
            "\u{25cf} Wrote a file, read a file\n\
             \u{251c} Read b.txt\n\
             \u{2514} No changes to b.txt; it already contains the requested content"
        );
    }

    // -- a group the model may still add to ----------------------------------

    #[test]
    fn an_open_groups_last_command_reads_as_running_until_the_model_moves_on() {
        let one = || calls().ran("printf one");
        let two = || one().ran("printf two");
        assert_eq!(one().text(), "\u{25cf} Running printf one");
        assert_eq!(two().text(), "\u{25cf} Running printf \u{b7} 2 calls");
        assert_eq!(
            two().closed().text(),
            "\u{25cf} Ran printf \u{b7} 2 calls \u{2713}"
        );
        assert_eq!(one().turn_over().text(), "\u{25cf} Ran printf one \u{2713}");
        // One that failed says so at once: nothing joins its row.
        assert_eq!(
            calls().exited("printf one", 1, "").text(),
            "\u{25cf} Exited 1 printf one"
        );
        let mixed = calls()
            .did(reads("a.txt"))
            .ran("printf one")
            .ran("printf two");
        assert_eq!(
            mixed.text(),
            "\u{25cf} Ran commands, read a file\n\
             \u{251c} Read a.txt\n\
             \u{2514} Running printf \u{b7} 2 calls"
        );
        assert_eq!(
            mixed.closed().text(),
            "\u{25cf} Ran commands, read a file \u{2713}\n\
             \u{251c} Read a.txt\n\
             \u{2514} Ran printf \u{b7} 2 calls"
        );
    }

    #[test]
    fn a_change_being_reviewed_is_not_in_the_group_and_the_group_reads_as_closed() {
        // `fx-approvals-40x120-write-ask`: the review says what it would do.
        let mut group = calls()
            .did(reads("a.txt"))
            .ran("ls")
            .running(writes("c.txt"));
        group.group.set_reviewing(true);
        assert_eq!(
            group.text(),
            "\u{25cf} Ran a command, read a file \u{2713}\n\
             \u{251c} Read a.txt\n\
             \u{2514} Ran ls"
        );
        group.group.set_reviewing(false);
        assert!(
            group.text().contains("\u{2514} Writing c.txt"),
            "{}",
            group.text()
        );
        // Alone, there is no block for it.
        let mut group = calls().running(writes("c.txt"));
        group.group.set_reviewing(true);
        assert_eq!(group.text(), "");
        assert_eq!(group.group.redraw(DARK, &[]), None);
    }

    #[test]
    fn a_question_is_never_part_of_a_group() {
        let mut group = ToolGroup::default();
        group.start(
            "q".into(),
            shown(&ASK_USER_QUESTION, json!({"questions": []})),
        );
        assert_eq!(text(&group), "");
        assert!(group.finish("q", done()).is_none());
    }

    #[test]
    fn a_rebuild_that_changed_nothing_is_not_drawn_again() {
        let mut group = ToolGroup::default();
        group.start("1".into(), command("ls"));
        assert!(group.redraw(DARK, &[]).is_some());
        assert!(group.drawn());
        assert_eq!(group.redraw(DARK, &[]), None);
        assert!(group
            .finish("1", ended(true, Outcome::Exited(0), ""))
            .is_some());
        // It may be joined still, so nothing on it changes.
        assert_eq!(group.redraw(DARK, &[]), None);
        group.close(false);
        assert!(group.redraw(DARK, &[]).is_some());
    }

    #[test]
    fn a_closed_group_keeps_only_the_calls_still_waiting_for_their_results() {
        let mut group = calls()
            .did(reads("a.txt"))
            .running(command("sleep 5"))
            .group;
        assert!(group.redraw(DARK, &[]).is_some());
        group.close(false);
        group.set_collapsed(true);
        let mut rest = group.unsettled();
        assert!(!rest.drawn(), "the closed block is the terminal's now");
        assert!(rest.collapsed);
        assert!(rest
            .finish("2", ended(true, Outcome::Exited(0), ""))
            .is_some());
        assert_eq!(text(&rest), "\u{25cf} Running sleep 5");
        rest.close(true);
        assert_eq!(text(&rest), "\u{25cf} Ran sleep 5 \u{2713}");
    }

    #[test]
    fn lines_written_under_a_group_are_its_blocks_last_rows() {
        let mut group = calls().ran("echo hi").closed().group;
        let trailer = ["[you] use capitals".to_string()];
        let block = group.redraw(DARK, &trailer).expect("the block changed");
        let rows: Vec<String> = block.rows.iter().map(|row| strip(row)).collect();
        assert_eq!(
            rows,
            ["\u{25cf} Ran echo hi \u{2713}", "", "[you] use capitals"]
        );
        assert_eq!(block.kinds.len(), 3);
        assert_eq!(block.redraws.len(), 3);
        assert!(block.redraws[2].is_none());
    }

    // -- calls the model is still writing ------------------------------------

    #[test]
    fn a_call_shows_before_it_begins_and_claims_nothing() {
        for (group, rows) in [
            (
                calls()
                    .writing(writes("w/out.txt"))
                    .writing(reads("w/README.md")),
                "Preparing 2 tool calls\n\
                 \u{251c} Writing out.txt\n\
                 \u{2514} Preparing to read README.md",
            ),
            (calls().writing(greps("x")), "Preparing to search x"),
            (calls().writing(globs("*.rs")), "Preparing to match *.rs"),
            (calls().writing(edits("a.rs")), "Writing an edit for a.rs"),
            (
                calls().writing(command("sleep 1; grep x y")),
                "Writing a command: sleep, grep",
            ),
            (
                calls().writing(command("ls")).writing(command("pwd")),
                "Writing 2 commands",
            ),
            (
                calls().writing(mcp_call("mcp_web_echo")),
                "Preparing to use Web to echo",
            ),
            (
                calls().did(greps("needle")).writing(greps("needle")),
                "Preparing to search needle \u{b7} 1 completed",
            ),
            (
                calls().did(greps("needle")).writing(greps("other")),
                "Preparing to search other \u{b7} 1 completed",
            ),
            (
                calls().did(reads("a.md")).writing(reads("a.md")),
                "Preparing to read a.md \u{b7} 1 completed",
            ),
            (
                calls().ran("ls").writing(command("pwd")),
                "Writing a command: pwd \u{b7} 1 completed",
            ),
        ] {
            assert_eq!(group.text(), format!("\u{25cf} {rows}"));
        }
        // A failure somebody saw keeps its row while its second try is
        // written.
        assert_eq!(
            calls()
                .did(greps("needle"))
                .did(greps("needle"))
                .failed(greps("needle"), "")
                .painted()
                .writing(greps("needle"))
                .text(),
            "\u{25cf} Searched \u{b7} preparing 1 call\n\
             \u{251c} Preparing to search needle \u{b7} 2 completed\n\
             \u{2514} Couldn't search needle"
        );
    }

    #[test]
    fn a_written_call_begins_in_its_own_row_and_is_forgotten_with_its_answer() {
        let mut group = calls().writing(command("ls")).painted().group;
        group.start("1".into(), command("ls"));
        assert_eq!(text(&group), "\u{25cf} Running ls");
        assert_eq!(group.calls.len(), 1);
        group.prepare("2".into(), reads("a.txt"));
        assert!(text(&group).contains("Preparing to read a.txt"));
        assert!(group.drop_prepared());
        assert_eq!(text(&group), "\u{25cf} Running ls");
        assert!(!group.drop_prepared());
        // A stop ends what was being written too.
        group.prepare("3".into(), reads("a.txt"));
        assert_eq!(group.cancel_running(), ["1".to_string(), "3".to_string()]);
    }

    #[test]
    fn a_command_waits_on_the_row_it_will_most_likely_end_on() {
        let before = "python3 check.py --input desktop/src/long-path-to-the-source/";
        let group = calls()
            .ran(&format!("{before}a.txt"))
            .did(reads("a.txt"))
            .ran(&format!("{before}b.txt"))
            .writing(command(&format!("{before}c.txt")));
        assert_eq!(
            group.text().lines().skip(1).collect::<Vec<_>>(),
            [
                "\u{251c} Writing a command: python3 check.py \u{b7} 2 completed",
                "\u{2514} Read a.txt"
            ]
        );
        // A row that failed says so, and the header counts the next one.
        let group = calls().exited("ls", 1, "").writing(command("ls"));
        assert!(group.text().contains("Exited 1 ls"), "{}", group.text());
        assert!(
            group.text().contains("preparing 1 call"),
            "{}",
            group.text()
        );
    }

    // -- commands that go on after their call --------------------------------

    fn about_a_command(action: &str, command: &str) -> Shown {
        shown(
            &terminal::TERMINAL,
            json!({"action": action, "session_id": "cmd-1"}),
        )
        .of_command(command.to_string())
    }

    fn goes_on() -> Finished {
        ended(true, Outcome::Running, "")
    }

    #[test]
    fn a_command_that_goes_on_keeps_its_row_through_the_calls_about_it() {
        let group = || {
            calls()
                .ran("printf a")
                .call(command("sh loop.sh"), goes_on())
        };
        let waits = || about_a_command("wait", "sh loop.sh");
        for (group, row) in [
            (group(), "Still running printf, sh loop.sh \u{b7} 2 calls"),
            // It has not ended, so no mark says how.
            (
                group().closed(),
                "Still running printf, sh loop.sh \u{b7} 2 calls",
            ),
            (
                group().running(waits()),
                "Waiting for printf, sh loop.sh \u{b7} 3 calls",
            ),
            (
                group().call(waits(), goes_on()),
                "Waiting for printf, sh loop.sh \u{b7} 3 calls",
            ),
            (
                group().call(waits(), goes_on()).turn_over(),
                "Waited for printf, sh loop.sh \u{b7} 3 calls",
            ),
            (
                group().call(waits(), ended(true, Outcome::Exited(0), "")),
                "Running printf, sh loop.sh \u{b7} 3 calls",
            ),
            (
                group()
                    .call(waits(), ended(true, Outcome::Exited(0), ""))
                    .closed(),
                "Ran printf, sh loop.sh \u{b7} 3 calls \u{2713}",
            ),
            (
                group().did(about_a_command("stop", "sh loop.sh")).closed(),
                "Stopped printf, sh loop.sh \u{b7} 3 calls \u{2713}",
            ),
        ] {
            assert_eq!(group.text(), format!("\u{25cf} {row}"));
        }
        // After other work too, and with why it failed.
        assert_eq!(
            calls()
                .call(command("sh loop.sh"), goes_on())
                .did(reads("a.txt"))
                .call(waits(), ended(true, Outcome::Exited(1), "bad input"))
                .closed()
                .text(),
            "\u{25cf} Ran a command, read a file \u{2717}\n\
             \u{251c} Exited 1 sh loop.sh \u{b7} 2 calls \u{b7} bad input\n\
             \u{2514} Read a.txt"
        );
    }

    #[test]
    fn a_command_that_ran_beside_one_that_goes_on_keeps_its_own_row_and_has_no_mark() {
        // One row with both would say that the one still running ran.
        let group = calls()
            .call(command("sleep 25"), goes_on())
            .ran("printf QUICK_OK")
            .closed();
        assert_eq!(
            group.text(),
            "\u{25cf} Ran commands\n\
             \u{251c} Still running sleep 25\n\
             \u{2514} Ran printf QUICK_OK"
        );
    }

    #[test]
    fn calls_about_a_command_of_another_group_share_a_row_and_run_none() {
        let waits = |command| about_a_command("wait", command);
        let group = calls()
            .call(waits("npm run dev"), ended(true, Outcome::Exited(0), ""))
            .did(about_a_command("stop", "npm run dev"))
            .closed();
        assert_eq!(
            group.text(),
            "\u{25cf} Stopped npm run dev \u{b7} 2 calls \u{2713}"
        );
        assert_eq!(
            calls()
                .did(reads("a.txt"))
                .call(waits("npm run dev"), goes_on())
                .call(waits("make"), goes_on())
                .closed()
                .text(),
            "\u{25cf} Checked shell sessions, read a file\n\
             \u{251c} Read a.txt\n\
             \u{251c} Waiting for npm run dev\n\
             \u{2514} Waiting for make"
        );
        // One about no command that runs is a call that failed.
        assert_eq!(
            calls()
                .failed(waits("session nobody"), "no command")
                .closed()
                .text(),
            "\u{25cf} Couldn't run session nobody"
        );
    }

    // -- what went wrong -----------------------------------------------------

    #[test]
    fn a_failed_call_says_what_it_tried_and_why_only_when_its_turn_ended_on_it() {
        let group = || calls().failed(greps("alpha"), "Path not found: nope");
        assert_eq!(group().text(), "\u{25cf} Couldn't search alpha");
        assert_eq!(group().closed().text(), "\u{25cf} Couldn't search alpha");
        assert_eq!(
            group().turn_over().text(),
            "\u{25cf} Couldn't search alpha \u{b7} Path not found: nope"
        );
        assert_eq!(
            group().did(reads("a")).turn_over().text(),
            "\u{25cf} Read a file\n\u{251c} Couldn't search alpha\n\u{2514} Read a"
        );
        // With little room the reason goes first.
        let row = group().turn_over().at(36).text();
        assert_eq!(
            row,
            "\u{25cf} Couldn't search alpha \u{b7} Path not \u{2026}"
        );
        assert_eq!(
            group().turn_over().at(30).text(),
            "\u{25cf} Couldn't search alpha"
        );
        // Collapsed, the header counts the one its turn ended on.
        let read = || {
            calls()
                .did(reads("README.md"))
                .failed(edits("README.md"), "text not found")
        };
        assert_eq!(
            read().turn_over().collapsed().text(),
            "\u{25cf} Read a file \u{b7} 1 failed"
        );
        assert_eq!(read().closed().collapsed().text(), "\u{25cf} Read a file");
        assert_eq!(read().turn_over().header(), "\u{25cf} Read a file");
    }

    #[test]
    fn a_failed_commands_reason_takes_the_free_width_and_its_steps_make_room() {
        let command =
            "git add -- src/a && echo b && ./scripts/check-surface.sh && echo ok && ./scripts/check-boundary.sh \
                       && cargo fmt && echo fmt && python3 -m unittest && echo done";
        for (cols, row) in [
            (
                120,
                "Exited 1 git add, echo, check-surface.sh +6 more \u{b7} Tracked personal paths found",
            ),
            (
                70,
                "Exited 1 git add, echo +7 more \u{b7} Tracked personal paths found",
            ),
            (50, "Exited 1 git add +8 more \u{b7} Tracked personal pat\u{2026}"),
            // The reason keeps its fewest cells, and with one less it goes.
            (37, "Exited 1 git add +8 more \u{b7} Tracked\u{2026}"),
            (36, "Exited 1 git add, echo, check-sur\u{2026}"),
        ] {
            let group = calls()
                .exited(command, 1, "Tracked personal paths found")
                .did(reads("notes.md"))
                .closed()
                .at(cols);
            assert_eq!(
                group.text().lines().nth(1),
                Some(format!("\u{251c} {row}").as_str()),
                "{cols}"
            );
        }
        // A wide character is never cut in two.
        let group = || {
            calls().exited(
                "sh check.sh paths",
                1,
                "Cafe\u{301} \u{627e}\u{5230}\u{7684}\u{8def}\u{5f84}",
            )
        };
        assert_eq!(
            group().at(40).text(),
            "\u{25cf} Exited 1 sh check.sh paths \u{b7} Cafe\u{301} \u{627e}\u{2026}"
        );
    }

    #[test]
    fn a_failed_change_keeps_its_reason_when_its_files_name_is_too_long() {
        let name = "release-notes-for-the-winter-update-with-every-change-listed-by-area.md";
        let row = |cols: u16| {
            let group = calls()
                .did(reads("notes.md"))
                .failed(edits(&format!("docs/{name}")), "text not found")
                .closed()
                .at(cols);
            let row = group
                .text()
                .lines()
                .nth(2)
                .expect("the edit's row")
                .to_string();
            assert!(
                row.starts_with("\u{2514} Couldn't edit release"),
                "{cols}: {row}"
            );
            assert!(wrap::width(&row) <= cols, "{cols}: {row}");
            row
        };
        assert!(
            row(60).ends_with("\u{2026} \u{b7} text not found"),
            "{}",
            row(60)
        );
        assert!(row(44).ends_with(" \u{b7} text not found"), "{}", row(44));
        // A reason without its file says nothing.
        assert!(!row(34).contains("text not found"), "{}", row(34));
        assert!(!row(26).contains("text not found"), "{}", row(26));
    }

    #[test]
    fn a_failure_the_model_mended_shows_as_the_try_that_worked() {
        for (group, row) in [
            (
                calls().failed(reads("a.txt"), "").did(reads("a.txt")),
                "Read a.txt \u{b7} 2nd try",
            ),
            (
                calls()
                    .failed(reads("a.txt"), "")
                    .failed(reads("a.txt"), "")
                    .did(reads("a.txt")),
                "Read a.txt \u{b7} 3rd try",
            ),
        ] {
            assert_eq!(group.closed().text(), format!("\u{25cf} {row}"));
        }
        // Other work mends nothing, and an MCP tool's next call may be other
        // work.
        for group in [
            calls().failed(reads("a.txt"), "").did(reads("b.txt")),
            calls()
                .failed(mcp_call("mcp_web_echo"), "")
                .did(mcp_call("mcp_web_echo")),
            calls()
                .failed(edits("tests/main.rs"), "text not found")
                .call(edits("src/main.rs"), changed(1, 1)),
        ] {
            let text = group.closed().text();
            assert!(text.contains("Couldn't"), "{text}");
            assert!(!text.contains("try"), "{text}");
        }
        // One somebody saw stays while the group is open.
        let seen = || {
            calls()
                .failed(reads("a.txt"), "")
                .painted()
                .did(reads("a.txt"))
        };
        assert!(
            seen().text().contains("Couldn't read a.txt"),
            "{}",
            seen().text()
        );
        assert_eq!(seen().closed().text(), "\u{25cf} Read a.txt \u{b7} 2nd try");
    }

    #[test]
    fn a_failed_change_folds_into_its_files_row_once_a_later_change_completes() {
        assert_eq!(
            calls()
                .did(reads("export.py"))
                .failed(edits("export.py"), "text not found")
                .call(edits("publish.py"), changed(1, 1))
                .failed(edits("export.py"), "text not found")
                .call(edits("export.py"), changed(1, 1))
                .closed()
                .text(),
            "\u{25cf} Edited files, read a file\n\
             \u{251c} Read export.py\n\
             \u{251c} Edited publish.py +1/-1\n\
             \u{2514} Edited export.py +1/-1 \u{b7} 2 failed"
        );
        // One after the last that landed keeps its row: the change it meant
        // may be missing.
        assert_eq!(
            calls()
                .call(edits("export.py"), changed(1, 1))
                .failed(edits("export.py"), "text not found")
                .closed()
                .text(),
            "\u{25cf} Edited a file\n\
             \u{251c} Edited export.py +1/-1\n\
             \u{2514} Couldn't edit export.py \u{b7} text not found"
        );
    }

    #[test]
    fn a_refused_or_stopped_call_keeps_its_own_row() {
        let text = calls()
            .did(reads("a.rs"))
            .denied(reads("b.rs"))
            .closed()
            .text();
        assert_eq!(
            text,
            "\u{25cf} Read a file \u{b7} 1 denied\n\u{251c} Read a.rs\n\u{2514} Denied b.rs"
        );
        let text = calls().denied(command("make")).ran("make").closed().text();
        assert_eq!(
            text,
            "\u{25cf} Ran a command \u{2713} \u{b7} 1 denied\n\u{251c} Denied make\n\u{2514} Ran make"
        );
        let text = calls().did(greps("a")).denied(greps("b")).closed().text();
        assert_eq!(
            text,
            "\u{25cf} Searched \u{b7} 1 denied\n\u{251c} Searched a\n\u{2514} Denied b"
        );
    }

    #[test]
    fn a_stop_is_said_once_under_the_group() {
        // A command's row names it, so the line under it does not.
        let mut group = calls().running(command("sleep 30")).group;
        assert_eq!(group.cancel_running(), ["1".to_string()]);
        group.close(true);
        assert_eq!(
            plain(&group),
            [
                "\u{25cf} Cancelled sleep 30",
                "",
                "\u{25aa} Cancelled \u{b7} What can xfx do differently?",
                "",
            ]
        );
        let line = &painted(&group, DARK)[2];
        assert!(
            line.starts_with(&format!(
                "{WORD}\u{25aa}{RESET}{HINT} Cancelled{RESET} \u{b7}"
            )),
            "{line:?}"
        );
        // A second stop finds nothing left to cancel.
        assert!(group.cancel_running().is_empty());
        assert!(group
            .finish("1", ended(true, Outcome::Exited(0), ""))
            .is_none());
        // Any other call it names, in the tool grey on either screen.
        let group = calls()
            .did(reads("a"))
            .running(edits("d/d.txt"))
            .stopped()
            .group;
        for palette in [DARK, LIGHT] {
            assert!(
                painted(&group, palette)[4].contains("\u{1b}[38;5;245md.txt"),
                "{palette:?}"
            );
        }
        assert_eq!(
            plain(&group)[4],
            "\u{25aa} Cancelled d.txt \u{b7} What can xfx do differently?"
        );
        // One that stopped several names none of them: their rows do.
        let group = calls()
            .running(command("sleep 71"))
            .running(mcp_call("mcp_fixture_echo"))
            .stopped()
            .group;
        assert_eq!(
            plain(&group)[1..],
            [
                "\u{251c} Cancelled sleep 71",
                "\u{2514} Cancelled using Fixture to echo",
                "",
                "\u{25aa} Cancelled \u{b7} What can xfx do differently?",
                "",
            ]
        );
        // Not under a group that is its header alone.
        let group = calls().running(command("sleep 30")).stopped().collapsed();
        assert_eq!(plain(&group.group), ["\u{25cf} Cancelled sleep 30", ""]);
        // Nor wider than the screen.
        let group = calls().running(edits(&"n".repeat(90))).stopped().at(24);
        assert_eq!(plain(&group.group).len(), 4);
        for row in painted(&group.group, DARK) {
            assert!(wrap::width(&row) <= 24, "{row:?}");
        }
    }

    // -- collapsed -----------------------------------------------------------

    #[test]
    fn a_collapsed_group_is_its_header_with_its_changed_lines() {
        let group = || {
            calls()
                .did(reads("runtime.rs"))
                .call(writes("note.txt"), changed(143, 0))
                .call(edits("main.rs"), changed(12, 3))
                .closed()
        };
        assert_eq!(group().header(), "\u{25cf} Edited files, read a file");
        assert_eq!(
            plain(&group().collapsed().group),
            ["\u{25cf} Edited files +155 -3, read a file", ""]
        );
        // A row that lists names is not one call's, so it is counted.
        for (group, header) in [
            (calls().did(reads("a")).did(reads("b")), "Read files"),
            (calls().did(reads("a")), "Read a"),
            (calls().ran("ls").ran("pwd"), "Ran commands \u{2713}"),
            (calls().ran("ls"), "Ran ls \u{2713}"),
        ] {
            assert_eq!(
                group.closed().collapsed().text(),
                format!("\u{25cf} {header}")
            );
        }
    }

    #[test]
    fn changed_lines_stay_when_a_name_is_cut_unless_they_are_half_the_row() {
        let row = |path: &str, added, removed, cols| {
            calls()
                .call(edits(path), changed(added, removed))
                .closed()
                .at(cols)
                .text()
        };
        assert_eq!(
            row("main.zig", 12, 3, 18),
            "\u{25cf} Edited m\u{2026} +12/-3"
        );
        assert_eq!(row("main.zig", 12, 3, 14), "\u{25cf} Edit\u{2026} +12/-3");
        assert_eq!(row("main.zig", 12, 3, 13), "\u{25cf} Edited mai\u{2026}");
        // A character of two cells that would cross the cut goes whole.
        assert_eq!(
            row(
                "\u{6587}\u{6863}\u{6587}\u{6863}\u{6587}\u{6863}\u{6587}.md",
                0,
                7,
                20
            ),
            "\u{25cf} Edited \u{6587}\u{6863}\u{6587}\u{2026} -7"
        );
    }

    // -- links ---------------------------------------------------------------

    #[test]
    fn a_file_name_links_only_to_the_file_the_tool_resolved_and_only_when_that_opens_safely() {
        let cases = [
            (
                "src/a.rs",
                Some("/u/my ws/src/a.rs"),
                Some("file:///u/my%20ws/src/a.rs"),
            ),
            // The path the model named is never the link: it can be a symlink
            // to a program.
            ("docs/plan.md", None, None),
            ("/opt/plan.md", None, None),
            (
                "notes.md",
                Some("/u/ws/real/real.md"),
                Some("file:///u/ws/real/real.md"),
            ),
            ("notes.md", Some("/u/ws/run.command"), None),
            ("notes.md", Some("/u/ws/run.COMMAND"), None),
            ("notes.md", Some("/u/ws/bin/tool"), None),
            // A name that could run gets no link, wherever it points.
            ("install.command", Some("/u/ws/real.md"), None),
            ("bin/xfx", Some("/u/ws/bin/xfx"), None),
            // A path that is not from the root names another file elsewhere.
            ("plan.md", Some("docs/plan.md"), None),
            // One cut short or spelled out names no file.
            ("plan.md", Some("/u/very\u{2026}/plan.md"), None),
            ("plan.md", Some("/u/pl\\x1ban.md"), None),
            ("plan.md", Some("/u/pl\u{1b}an.md"), None),
        ];
        for (path, file, link) in cases {
            for shown in [reads(path), edits(path)] {
                let mut finished = done();
                finished.file = file.map(str::to_string);
                let group = calls().call(shown, finished).closed().group;
                let row = &painted(&group, DARK)[0];
                match link {
                    Some(uri) => assert!(
                        row.contains(&format!(
                            "\u{1b}]8;;{uri}\u{1b}\\{}\u{1b}]8;;\u{1b}\\",
                            base_name(path)
                        )),
                        "{path}: {row:?}"
                    ),
                    None => assert!(!row.contains("\u{1b}]8;"), "{path}: {row:?}"),
                }
            }
        }
    }

    #[test]
    fn each_name_of_a_row_has_its_own_link_and_a_cut_closes_it() {
        let read = |name: &str| {
            (
                reads(name),
                Finished {
                    file: Some(format!("/w/{name}")),
                    ..done()
                },
            )
        };
        let mut group = calls();
        for name in ["alpha.rs", "beta.rs", "run.command"] {
            let (shown, finished) = read(name);
            group = group.call(shown, finished);
        }
        let row = &painted(&group.closed().group, DARK)[0];
        assert_eq!(row.matches("\u{1b}]8;;file://").count(), 2, "{row:?}");
        let (shown, finished) = read("a-long-name-for-a-file.rs");
        let mut group = calls().call(shown, finished).closed();
        for cols in 1..40 {
            group = group.at(cols);
            let row = &painted(&group.group, DARK)[0];
            assert!(wrap::width(row) <= cols, "{cols}: {row:?}");
            let opens = row.matches("\u{1b}]8;;file://").count();
            assert_eq!(
                opens,
                row.matches(hyperlink::CLOSE).count(),
                "{cols}: {row:?}"
            );
        }
        // Still running, nothing has said which file it is.
        let row = &painted(&calls().running(reads("alpha.rs")).group, DARK)[0];
        assert!(!row.contains("\u{1b}]8;"), "{row:?}");
    }

    // -- MCP -----------------------------------------------------------------

    #[test]
    fn an_mcp_row_says_the_server_and_tool_in_words() {
        for (group, row) in [
            (
                calls().running(mcp_call("mcp_web_echo")),
                "Using Web to echo",
            ),
            (calls().did(mcp_call("mcp_web_echo")), "Used Web to echo"),
            (
                calls().did(mcp_call("mcp_linear_getIssue")),
                "Got Linear issue",
            ),
            (
                calls().failed(mcp_call("mcp_web_echo"), "fixture refuses"),
                "Couldn't use Web to echo",
            ),
            (
                calls().denied(mcp_call("mcp_web_echo")),
                "Didn't use Web to echo \u{b7} denied",
            ),
            (
                calls().did(finds("echo text")),
                "Searched skills and tools for echo text",
            ),
            (
                calls().did(shown(&MCP_SELECT_TOOL, json!({"name": "mcp_web_echo"}))),
                "Loaded Web echo tool",
            ),
            (
                calls()
                    .did(mcp_call("mcp_web_echo"))
                    .did(reads("a"))
                    .did(mcp_call("mcp_web_echo")),
                "Used MCP tools, read a file\n\u{251c} Used Web to echo \u{d7}2\n\u{2514} Read a",
            ),
        ] {
            assert_eq!(group.text(), format!("\u{25cf} {row}"));
        }
        // No word of it is a command's.
        let rows = painted(&calls().did(mcp_call("mcp_web_echo")).group, DARK);
        assert_eq!(
            rows[0],
            format!("{HINT}\u{25cf}{RESET} {TEXT}Used Web to echo{RESET}")
        );
        let group = calls().running(mcp_call("mcp_web_echo"));
        assert!(!group.group.running_command() || group.group.running());
        assert_eq!(
            group.stopped().text(),
            "\u{25cf} Cancelled using Web to echo\n\n\
             \u{25aa} Cancelled using Web to echo \u{b7} What can xfx do differently?"
        );
    }

    /// The row of an MCP call its turn ended on, which `reason` was given for.
    fn mcp_failed(reason: &str) -> String {
        calls()
            .failed(mcp_call("mcp_web_echo"), reason)
            .turn_over()
            .text()
    }

    /// `reason` as a server's text is written, in one pass.
    fn one_pass(reason: &str) -> String {
        let words: Vec<&str> = reason
            .split([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
            .filter(|word| !word.is_empty())
            .collect();
        crate::mcp::terminal_safe(&words.join(" "))
    }

    #[test]
    fn a_blocks_kinds_and_drawings_name_each_row_it_has() {
        // Upstream projects the header and the calls again in the new theme
        // and draws a stopped group's own line from its bytes, so the header
        // and each row carry what they are in each mode, and the blank rows
        // and that line carry nothing. Collapsed, the header alone.
        let group = || {
            calls()
                .ran("echo \"hi\" 42 # note")
                .running(command("sleep 31"))
                .stopped()
                .group
        };
        let dark = group().redraw(DARK, &[]).expect("rows");
        let light = group().redraw(LIGHT, &[]).expect("rows");
        assert_eq!(
            dark.kinds,
            [
                DocumentRow::ToolGroup,
                DocumentRow::ToolGroup,
                DocumentRow::ToolGroup,
                DocumentRow::Plain,
                DocumentRow::ToolStopped,
                DocumentRow::Plain,
            ]
        );
        assert_eq!(dark.kinds, light.kinds);
        assert_eq!(dark.redraws, light.redraws);
        assert_eq!(dark.redraws.len(), dark.rows.len());
        for (index, (redraw, kind)) in dark.redraws.iter().zip(&dark.kinds).enumerate() {
            match redraw {
                Some(redraw) => {
                    assert_eq!(*kind, DocumentRow::ToolGroup, "row {index}");
                    assert_eq!(redraw.drawn(Mode::Dark), dark.rows[index]);
                    assert_eq!(redraw.drawn(Mode::Light), light.rows[index]);
                }
                None => assert_ne!(*kind, DocumentRow::ToolGroup, "row {index}"),
            }
        }
        let mut collapsed = group();
        collapsed.set_collapsed(true);
        let block = collapsed.redraw(DARK, &[]).expect("rows");
        assert_eq!(block.kinds, [DocumentRow::ToolGroup, DocumentRow::Plain]);
        assert!(block.redraws[0].is_some() && block.redraws[1].is_none());
    }

    /// The 40x120 screen these cases put a group on.
    fn screen() -> crate::tui::layout::Geometry {
        crate::tui::layout::solve(40, 120, 1).expect("a band")
    }

    /// `block` placed from row 1 down on a 120-column grid, as the frame
    /// records an append's rows, and a turn's summary (the dim grey, 245 on
    /// dark like the group's own) under them.
    fn on_a_grid(block: &Block, palette: Palette) -> (super::super::grid::Grid, u16) {
        let geometry = screen();
        let mut grid = super::super::grid::Grid::blank(geometry.rows, geometry.cols);
        let mut line = 1u16;
        for (index, row) in block.rows.iter().enumerate() {
            grid.place_row(line, row, &geometry);
            grid.record(line, block.kinds[index], block.redraws[index].clone());
            line += 1;
        }
        grid.place_row(
            line,
            &format!("{}  5s (\u{2191}8 \u{2193}240){RESET}", palette.dim()),
            &geometry,
        );
        (grid, line)
    }

    fn same_cells(a: &super::super::grid::Grid, b: &super::super::grid::Grid, last: u16) {
        for line in 1..=last {
            for column in 1..=a.cols() {
                assert!(
                    a.cell(line, column) == b.cell(line, column),
                    "row {line}, column {column}: {:?} against {:?}",
                    a.cell(line, column),
                    b.cell(line, column)
                );
            }
        }
    }

    #[test]
    fn a_theme_report_repaints_a_group_as_the_other_palette_would_draw_it() {
        // The 245 of a group's rows is upstream's statusline grey and goes to
        // 241 on a light screen; the summary under it is the dim grey, also
        // 245 on dark, and goes to 247. A command's words go 252 -> 238 and
        // the mark 255 -> 235. A stopped group's own line is not drawn again
        // but recoloured, so what it names, drawn 245 on either screen, is
        // 247 after the switch where a fresh light drawing has 245
        // (`p5-toolstop-retint`).
        let group = || {
            calls()
                .did(reads("a.txt"))
                .exited("echo boom; echo err >&2; exit 3", 3, "boom")
                .running(edits("d/30.txt"))
                .stopped()
                .group
        };
        let drawn = |palette: Palette| group().redraw(palette, &[]).expect("rows");
        let (mut repainted, last) = on_a_grid(&drawn(DARK), DARK);
        assert!(
            repainted.retint_document(last, &LIGHT, &screen()) > 0,
            "nothing was repainted"
        );
        let (fresh, _) = on_a_grid(&drawn(LIGHT), LIGHT);
        let stopped = (1..=last)
            .find(|&line| repainted.kind(line) == DocumentRow::ToolStopped)
            .expect("the stopped group's own line");
        same_cells(&repainted, &fresh, stopped - 1);
        let named = (1..=repainted.cols())
            .find(|&column| {
                matches!(repainted.cell(stopped, column),
                    Some(super::super::grid::Cell::Lead { grapheme, .. }) if grapheme == "3")
            })
            .expect("the name's `30`");
        let Some(super::super::grid::Cell::Lead { sgr, .. }) = repainted.cell(stopped, named)
        else {
            unreachable!()
        };
        assert_eq!(
            sgr.color().ok(),
            Some(crate::tui::check::Color::Indexed(247)),
            "what was stopped did not move as upstream's token table moves it"
        );

        // And back: a light screen reported dark again is the dark drawing --
        // a quoted string and a number too, which on light share 241 with the
        // statusline, and a comment, which on dark shares its 245
        // (`p5-toolgroup-retint-light`).
        let group = || calls().ran("echo \"hi\" 42").closed().group;
        let drawn = |palette: Palette| group().redraw(palette, &[]).expect("rows");
        let (mut back, last) = on_a_grid(&drawn(LIGHT), LIGHT);
        assert!(back.retint_document(last, &DARK, &screen()) > 0);
        same_cells(&back, &on_a_grid(&drawn(DARK), DARK).0, last - 1);
        // And light again, from the drawing rather than from what the dark
        // one left on the screen.
        assert!(back.retint_document(last, &LIGHT, &screen()) > 0);
        same_cells(&back, &on_a_grid(&drawn(LIGHT), LIGHT).0, last - 1);
    }

    #[test]
    fn a_command_is_coloured_as_a_fresh_colouring_would_in_each_mode() {
        // The colourings a group keeps are what the highlighter gives fresh,
        // in any order of switches: a group drawn again and again is the
        // group drawn once.
        let group = || calls().ran("echo \"hi\" 42").running(command("sleep 30"));
        let kept = group().group;
        for palette in [DARK, LIGHT, DARK, LIGHT, LIGHT, DARK, DARK] {
            assert_eq!(
                painted(&kept, palette),
                painted(&group().group, palette),
                "{palette:?}"
            );
        }
        assert_eq!(kept.colours.borrow().len(), 4, "two steps in two modes");
    }

    #[test]
    fn an_mcp_reason_spelled_by_the_channel_is_cut_as_one_pass_cuts_the_raw_one() {
        // Train 2's seam, at every cut point: the channel's spelling
        // ([`flattened`]) and then the MCP row's ([`server_spelled`]) give
        // what the row's spelling gives the server's words in one pass, for
        // a reason whose escapes, marks and wider-set characters the 256-byte
        // bound falls among, at every length from well under to well over it.
        let tails = [
            "\u{fe0f}\u{fe0f}\u{1b}\u{1b}\u{1b}x",
            "\u{ad}\\\u{202e}\u{9b}\u{7f}\u{ad}y",
            "\u{61c}\u{feff}\u{fe0f}\t\r\n\u{200b}\u{b}\u{3164}w",
        ];
        for tail in tails {
            for n in 150..300 {
                let raw = format!("lead \\ {}{tail}{tail}", "A".repeat(n));
                let crossed = flattened(&raw);
                let row = server_spelled(&crossed);
                assert_eq!(row, one_pass(&raw), "{n} {tail:?}");
                // Spelled twice it is the same: the row's text is a fixed
                // point of its own spelling.
                assert_eq!(server_spelled(&row), row);
            }
        }
        // Text that only looks like an escape -- a server's literal `\x1b`
        // -- is printable characters, which the channel's bound may cut as
        // it cuts any text, and reads the same as an escape once spelled: the
        // row keeps what reaches it within the bound, and spells it once.
        for n in 150..300 {
            let raw = format!(
                "lead {}\\x1b\\u{{202e}}\u{fe0f}\u{1b}\\x7f\\u{{9b}}z",
                "A".repeat(n)
            );
            let row = server_spelled(&flattened(&raw));
            assert!(row.len() <= crate::mcp::TERMINAL_SAFE_MAX_BYTES, "{n}");
            assert_eq!(server_spelled(&row), row);
        }
        // A backslash that begins no escape is a character like any other.
        assert_eq!(
            crate::mcp::terminal_safe_respelled("a\\xzz\\u{}b\\"),
            "a\\xzz\\u{}b\\"
        );
    }

    #[test]
    fn escape_shaped_server_text_at_the_bound_is_kept_whole_and_the_row_ends_before_it() {
        // The one place the row is not what one pass over the server's words
        // gives: text shaped like an escape (a literal `\x1b`) that
        // straddles the cut, byte 253, is kept whole as the channel's own
        // escapes are, so the row ends before it where one pass ends inside
        // it.
        // Straight to the row: 252 `A`, a literal `\x1b`, `Z`.
        let raw = format!("{}\\x1bZ", "A".repeat(252));
        assert_eq!(one_pass(&raw), format!("{}\\...", "A".repeat(252)));
        assert_eq!(
            mcp_failed(&raw),
            format!(
                "\u{25cf} Couldn't use Web to echo \u{b7} {}...",
                "A".repeat(252)
            )
        );
        // Through the channel: 244 `A`, U+00AD, a literal `\x1b`, `Z`. The
        // channel leaves U+00AD raw (2 bytes, 251 in all, under its bound);
        // the row names it in 8, which carries the literal across the cut.
        let raw = format!("{}\u{ad}\\x1bZ", "A".repeat(244));
        let crossed = flattened(&raw);
        assert_eq!(crossed, raw);
        assert_eq!(
            one_pass(&raw),
            format!("{}\\u{{00ad}}\\...", "A".repeat(244))
        );
        assert_eq!(
            mcp_failed(&crossed),
            format!(
                "\u{25cf} Couldn't use Web to echo \u{b7} {}\\u{{00ad}}...",
                "A".repeat(244)
            )
        );
    }

    #[test]
    fn an_mcp_reason_is_written_out_and_none_when_nothing_is_left_of_it() {
        // Its line breaks one space, an escape and a bidirectional override
        // spelled out.
        assert_eq!(
            mcp_failed("refused\r\n  by \u{1b}[31mthe\u{202e} server"),
            "\u{25cf} Couldn't use Web to echo \u{b7} refused by \\x1b[31mthe\\u{202e} server"
        );
        assert_eq!(mcp_failed("\u{b}"), "\u{25cf} Couldn't use Web to echo");
    }

    #[test]
    fn a_hostile_tool_name_is_written_out_on_every_row_it_reaches() {
        // A server's tool name with an escape and a bidirectional override in
        // it, through every row an MCP call can have, the stopped line and
        // the full transcript's rows: spelled out, never sent to the
        // terminal.
        const NAME: &str = "mcp_evil_\u{1b}[31m\u{202e}x";
        let hostile = || mcp_call(NAME);
        for (group, row) in [
            (
                calls().writing(hostile()),
                "Preparing to use Evil to \\x1b[31m\\u{202e}x",
            ),
            (
                calls().running(hostile()),
                "Using Evil to \\x1b[31m\\u{202e}x",
            ),
            (calls().did(hostile()), "Used Evil to \\x1b[31m\\u{202e}x"),
            (
                calls().denied(hostile()),
                "Didn't use Evil to \\x1b[31m\\u{202e}x \u{b7} denied",
            ),
            (
                calls().failed(hostile(), "boom").turn_over(),
                "Couldn't use Evil to \\x1b[31m\\u{202e}x \u{b7} boom",
            ),
            (
                calls().running(hostile()).stopped(),
                "Cancelled using Evil to \\x1b[31m\\u{202e}x",
            ),
        ] {
            for line in painted(&group.group, DARK)
                .iter()
                .chain(&group.group.expanded(DARK))
            {
                assert!(only_colours(line), "{line:?}");
                assert!(!strip(line).chars().any(obeyed_or_hidden), "{line:?}");
            }
            assert_eq!(group.header(), format!("\u{25cf} {row}"));
        }
    }

    // -- CALLROW-SAFE: a call's own row over what a terminal would act on ----

    /// `p5-call-row-safe`'s step: a command, a glob pattern and a read path,
    /// each carrying a right-to-left override, a left-to-right isolate, the
    /// Arabic letter mark, `ESC[2J`, a bare carriage return, a tab and the C1
    /// `U+009B`. The read fails, and its reason quotes the path.
    const UNSAFE_COMMAND: &str =
        "printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\u{1b}[2JE\rF\tG\u{9b}H' >/dev/null";
    const UNSAFE_PATTERN: &str = "n\u{202e}o\u{2066}p\u{061c}q\u{1b}7r\ts\u{9b}t\ru*.md";
    const UNSAFE_PATH: &str = "m\u{202e}n\u{2066}o\u{061c}p\u{1b}[2Jq\tr\u{9b}s\rt.txt";

    fn unsafe_calls() -> Calls {
        calls()
            .ran(UNSAFE_COMMAND)
            .did(globs(UNSAFE_PATTERN))
            .failed(
                reads(UNSAFE_PATH),
                &flattened(&format!("Path not found: {UNSAFE_PATH}")),
            )
            .turn_over()
    }

    /// A character no row may hand the terminal as itself: a control other
    /// than the escape (which [`only_colours`] reads), or a mark fx names
    /// (`isNonPrintingCodepoint`, `text_utils.zig:703-709@481104fd`) or xfx
    /// does (`U+061C`).
    fn obeyed_or_hidden(character: char) -> bool {
        let code = u32::from(character);
        (code < 0x20 && character != '\u{1b}')
            || code == 0x7f
            || (0x80..=0x9f).contains(&code)
            || (0x200b..=0x200f).contains(&code)
            || (0x2028..=0x202e).contains(&code)
            || (0x2060..=0x206f).contains(&code)
            || code == 0xfeff
            || code == 0x061c
    }

    /// Whether every escape in `row` is a colour (`ESC[…m`), the only ones
    /// a row writes.
    fn only_colours(row: &str) -> bool {
        let mut rest = row;
        while let Some(at) = rest.find('\u{1b}') {
            rest = &rest[at..];
            match super::super::pacer::escape_at(rest) {
                Some(len) if rest[..len].starts_with("\u{1b}[") && rest[..len].ends_with('m') => {
                    rest = &rest[len..];
                }
                _ => return false,
            }
        }
        true
    }

    #[test]
    fn a_calls_own_row_spells_its_argument_as_fx_spells_a_commands() {
        // `p5-call-row-safe`: the bare carriage return of the command one
        // space, `ESC` and the tab `\xNN`, the marks and the C1 `\u{NNNN}`.
        // The pattern and the path the same way without the projection (fx
        // hands those two to the terminal as they are, ledger
        // `call-row-raw-argument`). The Arabic letter mark is named on every
        // row.
        let group = unsafe_calls();
        assert_eq!(
            plain(&group.group)[1..4],
            [
                "├ Ran printf",
                r"├ Matched n\u{202e}o\u{2066}p\u{061c}q\x1b7r\x09s\u{009b}t\x0du*.md",
                r"└ Couldn't read m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq\x09r\u{009b}s\x0dt.txt · Path not found: m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq r\u{009b}s t.txt",
            ]
        );
        let expanded: Vec<String> = group
            .group
            .expanded(DARK)
            .iter()
            .map(|row| strip(row))
            .collect();
        assert_eq!(
            expanded,
            [
                r"● Ran printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\x1b[2JE F\x09G\u{009b}H' >/dev/null",
                r"● Matched n\u{202e}o\u{2066}p\u{061c}q\x1b7r\x09s\u{009b}t\x0du*.md",
                r"● Couldn't read m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq\x09r\u{009b}s\x0dt.txt: Path not found: m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq r\u{009b}s t.txt",
            ]
        );
    }

    #[test]
    fn a_call_row_with_a_long_argument_is_held_at_its_length() {
        // GRID-ROW-COST, item 5: a call's row keeps its whole argument, and
        // the reset written after it grew the row's buffer to twice the row --
        // Ctrl-O's block held 12 MiB for a row of 6. The bytes are the same
        // row.
        let pattern = "\u{261d}".repeat(1 << 16);
        let group = calls().did(globs(&pattern)).did(reads("a.txt")).group;
        for rows in [group.expanded(DARK), painted(&group, DARK)] {
            let long = rows
                .iter()
                .max_by_key(|row| row.len())
                .expect("the group's rows");
            assert!(
                long.len() > pattern.len(),
                "the row does not hold the argument whole"
            );
            assert!(
                long.capacity() < long.len() + long.len() / 8,
                "a row of {} bytes held {}",
                long.len(),
                long.capacity()
            );
        }
    }

    #[test]
    fn no_calls_row_hands_the_terminal_a_control_or_a_mark_at_any_width() {
        for cols in [1u16, 2, 10, 24, 40, 80, 120] {
            let group = unsafe_calls().at(cols).group;
            for row in painted(&group, DARK) {
                assert!(wrap::width(&row) <= cols, "{cols}: {row:?}");
                assert!(only_colours(&row), "{cols}: {row:?}");
                assert!(
                    !strip(&row).chars().any(obeyed_or_hidden),
                    "{cols}: {row:?}"
                );
            }
        }
    }

    #[test]
    fn a_commands_line_breaks_are_one_space_as_fxs_projection_makes_them() {
        // `projectRunCommandActivitySource` (`tool_presentation.zig:256-311
        // @481104fd`): a carriage return or a line feed ends a line, the
        // spaces and tabs that open the next one go with it, and one space
        // stands for the break -- once something came before it and only
        // when something follows. Another call's argument has its breaks
        // spelled.
        for (command_text, row) in [
            (
                "echo a\n  echo b\r\n\techo c\n",
                "Running echo a echo b echo c",
            ),
            ("\n\t ls", "Running ls"),
            ("a\tb\r", r"Running a\x09b"),
        ] {
            let group = calls().running(command(command_text)).group;
            assert_eq!(
                strip(&group.expanded(DARK)[0]),
                format!("\u{25cf} {row}"),
                "{command_text:?}"
            );
        }
        assert_eq!(
            calls().running(reads("a\nb\rc")).text(),
            r"● Reading a\x0ab\x0dc"
        );
    }

    #[test]
    fn a_command_that_never_ran_is_the_models_mistake_and_none_that_failed() {
        // Its request was wrong, so the next try stands for it, as for a read.
        let asked = |lines: u32| {
            command(&format!(
                "ls -l target/release/app 2>/dev/null && grep -rn word src | head -{lines}"
            ))
        };
        let refused = || calls().failed(asked(60), "2 invalid fields");
        assert_eq!(
            refused()
                .failed(asked(50), "1 invalid field")
                .did(asked(50))
                .closed()
                .text(),
            "\u{25cf} Ran ls, grep \u{b7} 3rd try \u{2713}"
        );
        assert_eq!(refused().closed().text(), "\u{25cf} Couldn't run ls, grep");
        // It says no command failed of a group whose others ran well.
        assert_eq!(
            refused().ran("printf done").closed().text(),
            "\u{25cf} Ran a command \u{2713}\n\
             \u{251c} Couldn't run ls, grep\n\
             \u{2514} Ran printf done"
        );
    }

    #[test]
    fn a_space_after_a_command_is_not_part_of_its_row() {
        let sixty = "grep -rn createWindow desktop/src/main.ts desktop/src/win.ts";
        assert_eq!(sixty.len(), 60);
        for (group, row) in [
            (
                calls().ran(&format!("{sixty} ")).closed(),
                format!("Ran {sixty} \u{2713}"),
            ),
            (
                calls().exited("ls missing-file ", 1, "").closed(),
                "Exited 1 ls missing-file".to_string(),
            ),
            (
                calls().ran("ls").ran("grep x a | wc -l; ").closed(),
                "Ran ls, grep \u{b7} 2 calls \u{2713}".to_string(),
            ),
        ] {
            assert_eq!(group.text(), format!("\u{25cf} {row}"));
        }
    }

    #[test]
    fn skills_share_a_row_while_they_are_read_and_after() {
        let skill = |name: &str| shown(&skill::SKILL, json!({ "name": name }));
        let first = || calls().did(skill("ship-gate"));
        for (group, row) in [
            (first(), "\u{25cf} Read skill ship-gate"),
            (
                first().running(skill("ci")),
                "\u{25cf} Reading skills ship-gate, ci",
            ),
            (
                first().did(skill("ci")).closed(),
                "\u{25cf} Read skills ship-gate, ci",
            ),
            (
                first().failed(skill("ci"), "").closed(),
                "\u{25cf} Read a skill\n\
                 \u{251c} Read skill ship-gate\n\
                 \u{2514} Couldn't load ci",
            ),
        ] {
            assert_eq!(group.text(), row);
        }
    }

    #[test]
    fn a_search_for_tools_reads_the_same_on_its_row_and_in_the_full_transcript() {
        let group = calls().did(finds("echo\u{1b}")).closed();
        let row =
            r"\u{25cf} Searched skills and tools for echo\x1b".replace(r"\u{25cf}", "\u{25cf}");
        assert_eq!(group.text(), row);
        assert_eq!(strip(&group.group.expanded(DARK)[0]), row);
    }

    #[test]
    fn a_long_argument_is_bounded_after_it_is_spelled_and_never_inside_an_escape() {
        // `encodeTerminalSafe` bounds what it writes, not what it reads, and
        // cuts back to the last whole token that leaves room for `...`
        // (`text_utils.zig:353-390@481104fd`): a command at the transcript's
        // reflow bound, 14 399 bytes, a file change's path at 4 096. Every
        // other argument fx writes as it came, at any length, and so here,
        // spelled.
        let pair = "A\u{202e}";
        let spelled_pair = r"A\u{202e}";
        let whole = |shown: Shown| strip(&calls().did(shown).group.expanded(DARK)[0]);
        let ends = |row: String, expected: String| {
            assert!(row == expected, "{}", &row[row.len() - 40..]);
        };
        ends(
            whole(command(&pair.repeat(5_000))),
            format!("\u{25cf} Ran {}A...", spelled_pair.repeat(1_599)),
        );
        ends(
            whole(writes(&pair.repeat(5_000))),
            format!("\u{25cf} Wrote {}A...", spelled_pair.repeat(454)),
        );
        ends(
            whole(reads(&pair.repeat(5_000))),
            format!("\u{25cf} Read {}", spelled_pair.repeat(5_000)),
        );
    }

    #[test]
    fn a_command_read_only_in_part_says_so_where_fx_says_nothing() {
        // fx reads a command's first 14 400 bytes and marks nothing when what
        // it read fits (`projectRunCommandActivitySource`, `tool_presentation.
        // zig:268@481104fd`): one that is mostly line breaks shows its head
        // alone, its tail hidden without a word. Here the row says it was cut
        // on Ctrl-O, where a row that hides its own tail is not safe to copy
        // (ledger `call-row-source-cut`) -- but only when something the row
        // would show is left. The transcript's own row names its steps, read
        // from the whole command.
        let breaks = "\n".repeat(14_400);
        for (command_text, row, steps) in [
            (
                format!("echo shown{breaks}echo hidden"),
                "Running echo shown...",
                "Running echo",
            ),
            (
                format!("echo shown{breaks} \t\r\n"),
                "Running echo shown",
                "Running echo",
            ),
            // A character the bound splits: the byte read is `\xNN`, as fx
            // writes it, and the rest is marked.
            (
                format!("echo shown{}\u{202e}z", "\n".repeat(14_389)),
                r"Running echo shown \xe2...",
                "Running echo",
            ),
        ] {
            let group = calls().running(command(&command_text));
            assert_eq!(
                strip(&group.group.expanded(DARK)[0]),
                format!("\u{25cf} {row}")
            );
            assert!(
                group.text().starts_with(&format!("\u{25cf} {steps}")),
                "{}",
                group.text()
            );
            // And spelled again, as the row spells what the channel spelled.
            let once = spelled(&command_text, terminal::TERMINAL.presentation());
            assert_eq!(spelled(&once, terminal::TERMINAL.presentation()), once);
        }
    }

    /// Where each of `raw`'s grapheme clusters ends once spelled: the places
    /// a cut of the spelled argument may fall without cutting one in two.
    fn cluster_ends(raw: &str) -> Vec<usize> {
        use unicode_segmentation::UnicodeSegmentation;
        let presentation = read::GLOB_FILES.presentation();
        let mut at = 0;
        let mut ends = vec![0];
        for cluster in raw.graphemes(true) {
            at += spelled(cluster, presentation).len();
            ends.push(at);
        }
        ends
    }

    /// The one row of a group that is matching `pattern`, on a screen `cols`
    /// wide, and the row the whole argument makes there.
    fn matching_at(pattern: &str, spelled: &str, cols: u16) -> (String, String) {
        let row = calls().running(globs(pattern)).at(cols).text();
        let whole = format!("\u{25cf} Matching {spelled}");
        (row, super::super::transcript::ellipsized(&whole, cols))
    }

    /// The widths a screen is tested at: the scenarios', a wide one, and the
    /// widest whose cut `wrap::width`, saturating at `u16::MAX`, still sees.
    const WIDTHS: [u16; 4] = [40, 120, 1000, u16::MAX - 1];

    #[test]
    fn the_transcripts_row_shows_at_every_width_what_the_whole_row_does_and_ctrl_o_the_whole() {
        // T-U4 rounds 2 and 3: a read's, a list's or a pattern's argument is
        // the model's at any length on fx's Ctrl-O (`formatExpandedChild`,
        // never clipped) -- up to the stream's 8 MiB here, four times that
        // spelled -- and every redraw of the open group drew it whole in both
        // modes (0.46 s a redraw for 8 MiB of `a`, receipts/cancel-marker/
        // round2). The transcript's own row shows at most a screen's width,
        // so it keeps what the widest screen shows and Ctrl-O's heading keeps
        // it all -- and at every width a screen shows exactly what it shows
        // of the whole row, with no cut inside one of the argument's
        // clusters, however many bytes one holds.
        let wide = usize::from(u16::MAX) + 1;
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
        let heavy = format!("e{}", "\u{301}".repeat(5000));
        let cases = [
            // Past any screen's width.
            "a".repeat(3 * wide),
            // Spelled eight times as wide as it came.
            "\u{9b}".repeat(wide),
            // One cluster of 196 609 code points that paints one cell, and
            // what follows it: on every screen.
            format!("a{}tail", "\u{301}".repeat(3 * wide)),
            // A run of ZWJ families, each one cluster: its joiners are
            // spelled, so each is 32 cells on the row.
            family.repeat(wide / 16),
            // A heavy cluster in the last column the row keeps, and one just
            // past it.
            format!("{}{heavy}bcd", "a".repeat(wide - 1)),
            format!("{}{heavy}bcd", "a".repeat(wide)),
        ];
        for pattern in cases {
            let spelled_whole = spelled(&pattern, read::GLOB_FILES.presentation());
            for cols in WIDTHS {
                let (row, all) = matching_at(&pattern, &spelled_whole, cols);
                assert!(
                    row == all,
                    "{cols} columns: {} bytes, {} whole",
                    row.len(),
                    all.len()
                );
            }
            // What it keeps is the argument up to the end of one of its
            // clusters, and no further than the widest screen shows. Its
            // *raw* clusters: these arguments reach the group unspelled, as
            // only a test hands one; through the channel the units are the
            // spelled text's (the next test).
            let group = calls().running(globs(&pattern)).group;
            let kept = group.calls[0].name();
            let (kept, cut) = match kept.strip_suffix("...") {
                Some(kept) if kept.len() < spelled_whole.len() => (kept, true),
                _ => (kept, false),
            };
            assert!(spelled_whole.starts_with(kept));
            assert!(
                cluster_ends(&pattern).contains(&kept.len()),
                "cut at byte {} of {}, inside a cluster",
                kept.len(),
                spelled_whole.len()
            );
            let cells = |text: &str| -> usize {
                super::super::wrap::painting(text)
                    .map(|painted| usize::from(super::super::wrap::cluster_width(painted.cluster)))
                    .sum()
            };
            assert!(
                cells(kept) <= wide,
                "the transcript's row keeps {} cells",
                cells(kept)
            );
            // Cut only when the whole is wider than that.
            assert_eq!(cut, cells(&spelled_whole) > wide);
            // Ctrl-O's heading is the whole argument.
            let heading = strip(&group.expanded(DARK)[0]);
            assert!(heading == format!("\u{25cf} Matching {spelled_whole}"));
        }
    }

    #[test]
    fn the_transcripts_row_cuts_a_spelled_argument_between_its_spellings() {
        // T-U4 round 3: the channel spells a call's argument as it crosses
        // (`super::super::bridge`'s `spelled_shown`), so the row is given
        // `\u{009b}` and `\x01` as text. Wherever the row's bound falls, it
        // falls between two of them, never inside one -- whatever runs
        // before them. T-U4-F: an Arabic number sign (U+0600), which no
        // spelling names, joins the `\` after it into one cluster (UAX #29
        // GB9b), so it runs before a spelling too, as the lead and between
        // spellings.
        let wide = usize::from(u16::MAX) + 1;
        let whole_spellings = |mut text: &str| {
            while !text.is_empty() {
                match ["\\u{009b}", "\\x01", "\u{600}"]
                    .iter()
                    .find(|token| text.starts_with(**token))
                {
                    Some(token) => text = &text[token.len()..],
                    None => return false,
                }
            }
            true
        };
        let leads = ["", "a", "ab", "abc", "abcd", "abcde", "abcdef", "abcdefg"];
        let prepended = ["\u{600}", "a\u{600}", "ab\u{600}", "\u{600}\u{600}"];
        let cases = leads
            .iter()
            .chain(&prepended)
            .map(|lead| (*lead, "\u{9b}\u{1}"))
            .chain(leads.iter().map(|lead| (*lead, "\u{600}\u{1}")))
            .chain(
                leads
                    .iter()
                    .map(|lead| (*lead, "\u{600}\u{9b}\u{600}\u{1}")),
            );
        for (lead, body) in cases {
            // Every body at least four cells a repeat: past any screen.
            let pattern = format!("{lead}{}", body.repeat(wide / 3));
            let event = super::super::bridge::UiEvent::ToolStart {
                call_id: "1".into(),
                tool: "glob_files".into(),
                shown: shown(&read::GLOB_FILES, json!({"pattern": pattern})),
            }
            .made_inert();
            let super::super::bridge::UiEvent::ToolStart {
                shown: spelled_shown,
                ..
            } = event
            else {
                panic!("a start");
            };
            let spelled_whole = spelled_shown.target.clone().expect("a pattern");
            let mut group = ToolGroup::default();
            group.start("1".into(), spelled_shown);
            let kept = group.calls[0].name();
            let kept = kept
                .strip_suffix("...")
                .unwrap_or_else(|| panic!("{lead:?} {body:?}: not cut"));
            let tokens = kept.strip_prefix(lead).expect("the lead");
            assert!(
                whole_spellings(tokens),
                "{lead:?} {body:?}: cut inside a spelling, ...{:?}",
                &tokens[tokens.len() - 12..]
            );
            for cols in WIDTHS {
                let (row, all) = matching_at(&spelled_whole, &spelled_whole, cols);
                assert!(row == all, "{lead:?} {body:?}, {cols} columns");
            }
        }
    }

    #[test]
    fn a_unit_of_the_row_is_a_cluster_or_a_spelling_with_what_joins_its_last_character() {
        // `inline`'s units: a cut falls between two of them. A mark after a
        // spelling joins the spelling's last character on the screen, so it
        // is the spelling's; a skin tone after one is too (an extend).
        for (text, unit) in [
            ("ab", "a"),
            ("e\u{301}\u{301}x", "e\u{301}\u{301}"),
            ("\\u{009b}x", "\\u{009b}"),
            ("\\x01\u{301}y", "\\x01\u{301}"),
            ("\\u{009b}\u{1f3fb}x", "\\u{009b}\u{1f3fb}"),
            ("\\u{10ffff}", "\\u{10ffff}"),
            // Not spellings: a bare backslash, too few or too many digits.
            ("\\xq1", "\\"),
            ("\\x0", "\\"),
            ("\\u{}", "\\"),
            ("\\u{1234567}", "\\"),
            ("\\u{12", "\\"),
        ] {
            assert_eq!(&text[..unit_at(text)], unit, "{text:?}");
        }
    }

    #[test]
    fn a_whole_argument_is_spelled_as_its_characters_are_one_by_one() {
        // `spelled_whole`'s one pass is `Spelling`'s token a character, the
        // Arabic letter mark's included, and text with nothing to spell comes
        // back as it is.
        for text in [
            "plain text",
            "a\u{9b}b\u{1}c\u{7f}d\u{202e}e\u{200d}f\u{feff}g\u{301}",
            "h\u{61c}i\u{9b}j",
            "\\u{009b} already spelled \\x01",
            "",
        ] {
            let mut spelling = Spelling::new(usize::MAX);
            for character in text.chars() {
                assert!(spelling.push(character));
            }
            assert_eq!(spelled_whole(text), spelling.finish(), "{text:?}");
        }
    }

    #[test]
    fn the_transcripts_row_keeps_what_a_terminal_draws_wider_whole_at_every_width() {
        // Train 6, join check 1 (T-U4 x CTRLO-WIDER). CTRLO-WIDER names the
        // scalars a terminal draws wider than xfx and fx count them on
        // Ctrl-O's file and tool lines and in an answer
        // (`super::super::drawn_wider`), not on this row: the transcript's
        // row is upstream's argument as written (ledger
        // `call-row-raw-argument`). So here a raw one is one of the row's
        // grapheme clusters, and a named form the model wrote itself,
        // `\u{261d}`, reads as one of the spellings the row keeps whole. T-U4
        // cuts the row by columns between whole units; wherever that cut
        // falls, it falls between two of either, and at 40, 120 and 1000
        // columns a screen shows what it shows of the whole row.
        let wide = usize::from(u16::MAX) + 1;
        let raw: [&str; 5] = [
            "\u{261d}",
            "\u{2e3a}",
            "\u{1f590}",
            "x\u{e0002}",
            "a\u{fe0f}",
        ];
        // Each spelling a unit of its own, and so each letter before one.
        let named: [&str; 7] = [
            r"\u{261d}",
            r"\u{2e3a}",
            r"\u{1f590}",
            "x",
            r"\u{e0002}",
            "a",
            r"\u{fe0f}",
        ];
        let filler = |n: usize| vec!["a"; n];
        let cases: Vec<(&str, Vec<&str>)> = vec![
            ("short, raw", raw.to_vec()),
            ("short, named", named.to_vec()),
            ("raw, past any screen", raw.repeat(wide / 4)),
            ("named, past any screen", named.repeat(wide / 40)),
            (
                "a raw one at the cut",
                [filler(wide - 1), raw.to_vec()].concat(),
            ),
            (
                "a named one across the cut",
                [filler(wide - 4), named.to_vec()].concat(),
            ),
            // One of them with a skin-tone modifier: one cluster of two
            // scalars, the base in the row's last column and the modifier
            // past it. Cut between the two, the row would end on half of
            // it.
            (
                "a raw one and its modifier across the cut",
                [filler(wide - 1), vec!["\u{261d}\u{1f3fb}", "z"]].concat(),
            ),
        ];
        for (why, units) in cases {
            let pattern: String = units.concat();
            let spelled = crate::tools::question::terminal_safe(&pattern).into_owned();
            // Where each unit ends once spelled: the places a cut may fall.
            let mut ends = vec![0];
            for unit in &units {
                let last = *ends.last().expect("a start");
                ends.push(last + crate::tools::question::terminal_safe(unit).len());
            }
            assert_eq!(*ends.last().expect("an end"), spelled.len(), "{why}");
            for cols in [40, 120, 1000] {
                let (row, all) = matching_at(&pattern, &spelled, cols);
                assert_eq!(row, all, "{why}: {cols} columns");
            }
            let group = calls().running(globs(&pattern)).group;
            let kept = group.calls[0].name();
            let kept = match kept.strip_suffix("...") {
                Some(cut) if cut.len() < spelled.len() => cut,
                _ => kept,
            };
            assert!(spelled.starts_with(kept), "{why}");
            assert!(
                ends.contains(&kept.len()),
                "{why}: cut at byte {} of {}, inside a unit",
                kept.len(),
                spelled.len()
            );
        }
    }

    #[test]
    fn a_unit_ends_before_a_spelling_whatever_joins_its_backslash() {
        // T-U4-F: a character UAX #29 calls Prepend (GB9b: U+0600-0605,
        // U+06DD, U+070F, ...) joins the character after it into one cluster,
        // a spelling's `\` included, and the channel leaves every one of them
        // as it is. Every character that joins a following `\` and is not
        // spelled is its own unit, and the spelling after it is one.
        use unicode_segmentation::UnicodeSegmentation;
        let mut joiners = Vec::new();
        for character in (0..=0x10_ffff).filter_map(char::from_u32) {
            let text = format!("{character}\\x01z");
            let joins = text.graphemes(true).next().map(str::len) != Some(character.len_utf8());
            let unspelled = matches!(
                crate::tools::question::terminal_safe(&text[..character.len_utf8()]),
                std::borrow::Cow::Borrowed(_)
            ) && character != '\u{061c}';
            if joins && unspelled {
                joiners.push(character);
                assert_eq!(
                    unit_at(&text),
                    character.len_utf8(),
                    "U+{:04X} took the spelling's `\\` into its unit",
                    u32::from(character)
                );
                assert_eq!(unit_at(&text[character.len_utf8()..]), 4, "the spelling");
            }
        }
        assert!(
            joiners.contains(&'\u{600}') && joiners.contains(&'\u{70f}'),
            "{joiners:?}"
        );
        // A `\` that starts no spelling stays in the cluster that took it.
        assert_eq!(unit_at("\u{600}\\q"), "\u{600}\\".len());
    }

    // -- a turn's recap ------------------------------------------------------

    #[test]
    fn a_recap_says_what_a_turn_changed_and_ran() {
        let recap = |calls: &[(Shown, Finished)]| {
            let mut recap = Recap::default();
            for (shown, finished) in calls {
                recap.note(shown.clone(), finished.clone());
            }
            recap.words()
        };
        let ran = |text: &str, code| (command(text), ended(true, Outcome::Exited(code), ""));
        assert_eq!(recap(&[]), "");
        assert_eq!(
            recap(&[
                (edits("main.rs"), changed(2, 1)),
                ran("sh build.sh", 2),
                ran("sh build.sh", 0),
                (reads("a"), done()),
            ]),
            "1 file changed +2 -1 \u{b7} ran 2 commands \u{b7} "
        );
        assert_eq!(recap(&[ran("ls", 0)]), "Ran 1 command \u{b7} ");
        assert_eq!(
            recap(&[
                (writes("a"), changed(3, 0)),
                (edits("./a"), changed(1, 0)),
                (edits("b"), done())
            ]),
            "2 files changed +4 \u{b7} "
        );
        assert_eq!(recap(&[(reads("a"), done())]), "Explored 1 file \u{b7} ");
        assert_eq!(
            recap(&[
                (reads("a"), done()),
                (reads("b"), done()),
                (reads("a"), done())
            ]),
            "Explored 2 files \u{b7} "
        );
        // A look at a command that goes on is none.
        assert_eq!(
            recap(&[
                (command("sh loop.sh"), goes_on()),
                (about_a_command("wait", "sh loop.sh"), goes_on()),
            ]),
            "Ran 1 command \u{b7} "
        );
        // What was refused, stopped or failed did nothing.
        assert_eq!(
            recap(&[
                (writes("a"), ended(false, Outcome::Denied, "")),
                (command("ls"), ended(false, Outcome::Cancelled, "")),
                (reads("a"), ended(false, Outcome::Finished, "gone")),
            ]),
            ""
        );
    }

    #[test]
    fn a_changed_file_is_found_by_its_name_and_not_by_asking_every_row() {
        // The row `Same::joins` finds, whatever a file is named by, and for five
        // hundred files no more questions than for one.
        let names = ["a", "./a", "b", "link", "dir/../b", "c"];
        let files = [None, Some("/real/a"), Some("/real/b")];
        let mut seed = 7usize;
        for _ in 0..300 {
            let mut group = ToolGroup::default();
            for id in 0..9 {
                let mut next = |count: usize| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    (seed >> 33) % count
                };
                group.start(id.to_string(), writes(names[next(names.len())]));
                if next(4) > 0 {
                    let finished = Finished {
                        file: files[next(files.len())].map(str::to_string),
                        ..changed(1, 0)
                    };
                    assert!(group.finish(&id.to_string(), finished).is_some());
                }
            }
            let mut wanted: Vec<Row<'_>> = Vec::new();
            for (index, call) in group.calls.iter().enumerate() {
                let same = Same::of(call);
                match wanted.iter().position(|row| same.joins(row)) {
                    Some(at) => wanted[at].add(call, index, 0),
                    None => {
                        wanted.push(Row::new(call, index, same));
                        wanted.last_mut().expect("it").add(call, index, 0);
                    }
                }
            }
            let shape = |rows: &[Row<'_>]| -> Vec<(usize, usize, usize)> {
                let shape = |row: &Row<'_>| (row.began, row.index, row.calls);
                rows.iter().map(shape).collect()
            };
            let got = rows(&group.calls, &Retries::default(), true, false);
            assert_eq!(shape(&got), shape(&wanted));
        }

        let mut calls = Calls::default();
        for n in 0..500 {
            calls = calls.call(writes(&format!("made{n}.txt")), changed(1, 0));
        }
        ROWS_ASKED.with(|asked| asked.set(0));
        let block = calls.group.block(DARK);
        assert_eq!(block.rows.len(), 502);
        assert_eq!(ROWS_ASKED.with(std::cell::Cell::get), 0);
    }
}
