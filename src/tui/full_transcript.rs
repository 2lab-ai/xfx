//! The full transcript: the screen `C-o` opens over the conversation
//! (`src/ui/full_transcript_screen.zig`, its lines' words
//! `src/core/output/full_transcript_metadata.zig`, its keys
//! `src/core/app/input_full_transcript_runtime.zig`, `vercel-labs/fx`
//! v0.0.21).
//!
//! The inline transcript is the conversation as it is read; this is the same
//! conversation as it was **recorded**: when each thing happened, a line for
//! every request to a model with its time and tokens, and under each tool call
//! what it was called with and what it returned -- a command's output, a file's
//! lines, the change it made -- which the inline group never shows (upstream's
//! e2e `tui-command-permissions.test.ts:1118`, "keeps command output exclusive
//! to Ctrl-O").
//!
//! ```text
//! ┃ run the checks
//!   Dec 23 14:05:52
//!
//!   Reading first.
//!   14:05:52 · model-a · 0.0 s · in 1,200 · out 40
//!
//! ● Exited 3 echo boom; echo err >&2; exit 3
//!     14:05:52
//!     boom
//!     err
//!     exit code 3
//!
//!   esc close · pgup/pgdn scroll
//! ```
//!
//! # Where the record comes from
//!
//! **What the document was given, as it was given it**, and nothing parsed back
//! out of the screen. The shell tells this module about each thing it writes at
//! the moment it writes it -- the card, the answer as the markdown presenter
//! completes it, a notice, a tool call's row, a question's resolution, the
//! turn's summary -- so the entries are in
//! the document's own order and say what the document says. What the document
//! is never given -- a call's arguments and its whole result, and the requests
//! themselves -- comes from the session's journal: [`Teed`] stands between the
//! turn and the recorder on the runtime thread and hands each of those to the
//! UI as it is written down. The UI thread never waits on the runtime for any
//! of it, and never reads the log back. A change's diff comes the same way
//! (`TurnJournal::change_made`), for every change, reviewed or not.
//!
//! What only this screen says stands among them where it happened: the session
//! a launch assembled ([`session_record`]), what a turn's skills left out, and
//! each request to the model ([`FullTranscript::called`]). A resumed session is
//! recorded by the writes that replay it, its calls' details read off the log
//! ([`details_of`]) and its entries stamped with the log's times
//! ([`FullTranscript::stamp_with`]).
//!
//! # The screen
//!
//! The terminal's alternate buffer, through the machinery the approval review
//! uses (`super::frame`'s `enter_alternate`, `repaint_alternate`,
//! `restore_primary`), so the primary document is exactly as it was when the
//! screen closes. The record, a blank row and the keys. It opens at
//! the tail and follows it while it is there. While it is not, it keeps the
//! entry it shows, and how far into it, across a page that rebuilds or a
//! width that changes ([`position`]). It has every entry of the session at
//! once, where upstream lays out a page of them at a time and reads the ones
//! before a compaction back from the log: so nothing is skipped at a page's
//! edge, and a compaction takes nothing off the screen.
//!
//! # What differs from upstream's screen, and why
//!
//! * A call the Gateway routed to another model than the one it was asked for
//!   does not say so: xfx has no aliases.
//! * A change made before the log kept changes has no diff.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use crate::agent::TurnJournal;
use crate::gateway::protocol::Completion;
use crate::gateway::ProviderError;
use crate::markdown;
use crate::permission::ApprovalDiff;
use crate::session::event::system_now_ms;
use crate::session::{CallEnd, ModelCall, SessionEvent, ToolEnding, TurnStep};
use crate::tools::head_tail::HeadTail;
use crate::tools::question::{SavedAnswer, ASK_USER_QUESTION};
use crate::tools::{Activity, LineChanges, Outcome, Registry, Shown};

use super::approval_view::{Line as ReviewLine, Review};
use super::blocks;
use super::bridge::{self, UiEvent};
use super::frame::clip;
use super::input::Action;
use super::notice::{Notice, Tone};
use super::status_note::StatusNote;
use super::theme::{DocumentRow, Mode, Palette};
use super::toolgroup::ToolGroup;
use super::transcript::{ellipsized, recoloured, Gutter, Landed, Role, Transcript};
use super::wrap;

pub(crate) mod call;
mod position;
mod tool_status;

use position::{ItemRow, Reading};

/// The keys, on the screen's last row (`composeTranscriptViewerFooterFrame`,
/// `paint_plan.zig`).
pub(crate) const KEYS: &str = "esc close \u{b7} pgup/pgdn scroll";

/// The rows under the record: a blank one and the keys
/// (`transcript_viewer_gap_rows`, `transcript_viewer_rows`,
/// `footer_layout.zig`).
const FOOTER_ROWS: usize = 2;

/// What every row under a call's own line starts with, and every row after an
/// entry's first: no rails here (`detail_indent`,
/// `full_transcript_screen.zig`).
const DETAIL: &str = "    ";

/// The welcome line's id on a page ([`FullTranscript::measure`]).
const WELCOME: usize = 0;

/// How many rows an arrow key moves the screen
/// (`transcript/runtime.zig:6876`, `full_transcript_wheel_rows`).
const ARROW_ROWS: usize = 3;

/// How much of one text of a call's result this screen keeps: all the
/// registry lets a result be (`ToolLimits::max_output_bytes`), so what the
/// log holds is what is shown. Only a log no such registry wrote holds more.
///
/// This is the UI thread's copy, which it wraps again on every resize.
/// Upstream pages a large result out of its result store instead.
const RESULT_BYTES: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// The full-detail records
// ---------------------------------------------------------------------------

/// How many tool names the session record lists before `+N more`
/// (`session_tool_name_preview_max`, `app_bootstrap_runtime.zig`).
const SESSION_TOOLS_SHOWN: usize = 8;

/// The record of the session a fresh launch assembled
/// (`writeSessionAssemblyBody`, `app_bootstrap_runtime.zig`).
///
/// The instructions are xfx's own text; a project's are read again at each
/// turn, and `/status` says how large both are then. The skills are being
/// looked for as this is written (`super::held_skills`). `effort: auto` is
/// upstream's word for an effort nobody chose. The servers are named each with
/// its connection and, once it is ready, its tools, the first ten and a count
/// of the rest, or `none`.
pub(crate) fn session_record(
    provider: &str,
    model: &str,
    tools: &[&str],
    mcp: &[crate::mcp::runtime::ServerView],
    instructions: usize,
) -> Notice {
    let mut body = format!(
        "provider: {provider} \u{b7} model: {model} \u{b7} effort: auto\n\
         system prompt: {instructions} bytes\n\
         tools the model can use: {}",
        tools.len()
    );
    if !tools.is_empty() {
        let shown = tools.len().min(SESSION_TOOLS_SHOWN);
        body.push_str(&format!(" ({}", tools[..shown].join(", ")));
        if tools.len() > shown {
            body.push_str(&format!(", +{} more", tools.len() - shown));
        }
        body.push(')');
    }
    body.push_str("\nskills: still loading\nMCP servers: ");
    body.push_str(&servers(mcp));
    Notice::neutral("session", body)
}

/// The configured servers, as the session record names them.
fn servers(servers: &[crate::mcp::runtime::ServerView]) -> String {
    use crate::mcp::runtime::Connection;
    const SHOWN: usize = 10;
    if servers.is_empty() {
        return "none".to_string();
    }
    let named: Vec<String> = servers
        .iter()
        .take(SHOWN)
        .map(|server| {
            let connection = match server.connection {
                Connection::Disconnected => "disconnected",
                Connection::Disabled => "disabled",
                Connection::Connecting => "connecting",
                Connection::Retrying => "retrying",
                Connection::Ready => "ready",
                Connection::Failed => "failed",
            };
            match server.tool_count {
                Some(tools) => format!("{} ({connection}, {tools} tools)", server.name),
                None => format!("{} ({connection})", server.name),
            }
        })
        .collect();
    let mut line = named.join(", ");
    if servers.len() > SHOWN {
        line.push_str(&format!(", +{} more", servers.len() - SHOWN));
    }
    line
}

// ---------------------------------------------------------------------------
// what the runtime hands over
// ---------------------------------------------------------------------------

/// What the session's journal knows about a call that the document is never
/// given, on its way to this screen ([`Teed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Detail {
    /// What the call was made with, one argument per row
    /// (`appendFullSemanticArguments`, `full_transcript_screen.zig:6452-6530`).
    Arguments(Vec<Argument>),
    /// What a command printed, and how it stopped when that was not a clean
    /// exit (`appendInlineCommandResult`, `appendCommandProcessPresentation`,
    /// `:6765-6860`).
    Command {
        output: String,
        status: Option<String>,
    },
    /// Anything else the tool returned to the model, made readable the way
    /// upstream makes it (`tool_result_display.contentForDisplay`).
    Result(String),
    /// The change a file call made: the part of the file it touched, before
    /// and after, as the plan the change was judged on carries it -- upstream
    /// keeps one per change for this screen (`diff_block` entries,
    /// `full_transcript_screen.zig:5731-5760`).
    Change(ApprovalDiff),
    /// When a replayed call's result was written, in Unix milliseconds: a live
    /// one is of the moment it began.
    At(i64),
}

/// One argument of a call: `name: value`, the value as the model sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Argument {
    pub(crate) name: String,
    pub(crate) value: String,
    /// Whether the value was a JSON string the call's own line could show as the
    /// model wrote it: the only kind left out when the line already shows it
    /// (`argumentVisibleInToolHeading`, `full_transcript_screen.zig`). One
    /// holding anything the line spells, a control or a mark, is never found
    /// there, which is judged here, before anything is spelled.
    pub(crate) text: bool,
}

impl Detail {
    /// The same detail with nothing left in it that a terminal would act on
    /// or that would hide or reorder the text around it: all of it is the
    /// model's or a tool's.
    ///
    /// An argument, a result and a command's output are spelled as fx v0.0.16
    /// spells them on this screen ([`detail_spelled`]); a change's sides are
    /// still made inert (`super::bridge::inert`), the diff rows' own spelling
    /// being theirs. Idempotent: what it writes is printable ASCII.
    pub(crate) fn made_inert(self) -> Self {
        let spelled = |text: String| detail_spelled(&text, FOUR_CELLS);
        match self {
            Detail::Arguments(arguments) => Detail::Arguments(
                arguments
                    .into_iter()
                    .map(|argument| Argument {
                        name: spelled(argument.name),
                        value: spelled(argument.value),
                        text: argument.text,
                    })
                    .collect(),
            ),
            Detail::Command { output, status } => Detail::Command {
                // The tab is the row's to draw to its stop (`indented`).
                output: detail_spelled(&output, "\t"),
                status: status.map(spelled),
            },
            Detail::Result(text) => Detail::Result(spelled(text)),
            Detail::At(at_ms) => Detail::At(at_ms),
            Detail::Change(change) => {
                let inert = |text: String| bridge::inert(&text).into_owned();
                Detail::Change(ApprovalDiff {
                    before: inert(change.before),
                    after: inert(change.after),
                    ..change
                })
            }
        }
    }
}

/// What fx writes for a tab in a call's argument or result: four spaces,
/// wherever it stands (`TerminalSafeIndentedWriter.append`,
/// `full_transcript_screen.zig:5171-5172@481104fd`).
const FOUR_CELLS: &str = "    ";

/// `text` as fx v0.0.16 writes a call's detail on this screen
/// (`TerminalSafeIndentedWriter`, `full_transcript_screen.zig:5147-5194@481104fd`,
/// for an argument, `appendFullSemanticArguments`, `:6681-6695`, and a
/// result, `appendStoredResultContent`, `:5196-5229`, and `:6856-6864`):
///
/// * a line feed ends the line, and stays (`:5167-5170`);
/// * a tab is `tab` -- [`FOUR_CELLS`] there; a command's output keeps its
///   own for the row to draw (`wrapLiteralCommandOutput`,
///   `assistant_wrap.zig:524-546@481104fd`);
/// * everything else is fx's `terminalSafeToken`
///   (`text_utils.zig:643-667@481104fd`), which is
///   [`crate::tools::question::terminal_safe`]: every other C0 control and
///   `DEL` `\xNN` -- a carriage return too, at a line's end or not -- and the
///   C1 controls, the zero-width and directional marks, the separators, the
///   embeddings, overrides and isolates and the byte-order mark `\u{NNNN}`;
/// * and the Arabic letter mark (`U+061C`), which fx writes as itself, is
///   `\u{061c}` too: it reorders the text around it as the marks fx names do
///   (`approval_view`'s `reorders`; `scripts/fxcap/parity-ledger.toml`,
///   `ctrl-o-command-marks`);
/// * and so is a character a terminal draws wider than it is counted
///   ([`drawn_wider_named`]), which fx also writes as itself.
///
/// A command's output reaches this after [`command_stream`] has done what
/// fx's decoder does with its escapes and carriage returns; what is left of
/// either is spelled here. fx names the marks in an argument and a result,
/// not in a command's output (`command_output_content.zig:171-173@481104fd`);
/// here they are named in all three -- copying the raw ones is not safe
/// (`ctrl-o-command-marks`).
fn detail_spelled(text: &str, tab: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let mut spelled_line = String::with_capacity(line.len());
        for (index, piece) in line.split('\t').enumerate() {
            if index > 0 {
                spelled_line.push_str(tab);
            }
            let spelled = crate::tools::question::terminal_safe(piece);
            if spelled.contains('\u{061c}') {
                spelled_line.push_str(&spelled.replace('\u{061c}', "\\u{061c}"));
            } else {
                spelled_line.push_str(&spelled);
            }
        }
        out.push_str(&drawn_wider_named(&spelled_line));
    }
    out
}

/// The details one journal record carries, by the call they belong to.
fn details(event: &SessionEvent) -> Vec<(String, Detail)> {
    match event {
        SessionEvent::AssistantMessage { tool_calls, .. } => tool_calls
            .iter()
            .map(|call| {
                (
                    call.id.clone(),
                    Detail::Arguments(arguments(&call.name, &call.input)),
                )
            })
            .collect(),
        SessionEvent::ToolResult {
            call_id,
            tool,
            output,
            ..
        } => vec![(call_id.clone(), result(tool, output))],
        _ => Vec::new(),
    }
}

/// What the full transcript shows of each call a saved turn made -- its
/// arguments and its whole result -- read off the steps the log kept, as
/// [`details`] reads them off the events a live turn journals; upstream's
/// resume replays a call through the adapters a live one went through
/// (`writeCompletedToolResult`, `app_session_runtime.zig:4970-5030`).
///
/// The entry point a resumed session's record is filled from
/// (`super::hydration`): the details go to [`FullTranscript::observe`] as
/// [`UiEvent::ToolDetail`]s before the turn's rows are replayed, and wait for
/// them there. `at_ms` is when each step was written.
pub(crate) fn details_of(steps: &[TurnStep], at_ms: &[i64]) -> Vec<(String, Detail)> {
    let mut found = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        match step {
            TurnStep::Assistant { tool_calls, .. } => {
                found.extend(tool_calls.iter().map(|call| {
                    (
                        call.id.clone(),
                        Detail::Arguments(arguments(&call.name, &call.input)),
                    )
                }));
            }
            TurnStep::ToolResult {
                call_id,
                tool,
                output,
                ending,
                change,
                ..
            } => {
                // What the log has of a stopped call is what the model is told
                // of it, which is what its line says.
                if *ending != Some(ToolEnding::Cancelled) {
                    found.push((call_id.clone(), result(tool, output)));
                }
                found.extend(
                    at_ms
                        .get(index)
                        .map(|at| (call_id.clone(), Detail::At(*at))),
                );
                // After the result, where a live turn's journal hands it over
                // ([`TurnJournal::change_made`] follows the result's record).
                if let Some(change) = change {
                    found.push((
                        call_id.clone(),
                        Detail::Change(ApprovalDiff {
                            before: change.before.clone(),
                            after: change.after.clone(),
                            first_line: usize::try_from(change.first_line).unwrap_or(usize::MAX),
                            lines_below: usize::try_from(change.lines_below).unwrap_or(usize::MAX),
                        }),
                    ));
                }
            }
            TurnStep::ToolFeedback { .. } | TurnStep::Steered { .. } => {}
        }
    }
    found
}

/// A call's arguments, in the order its tool's schema declares them.
///
/// Upstream lists them in the order the model wrote them; xfx's JSON values
/// keep no order of their own (`serde_json` sorts an object's keys), so the
/// schema's order -- `path`, then `old_string`, then `new_string` -- stands in
/// for it, and anything the schema does not name follows in the order the map
/// gives.
fn arguments(tool: &str, input: &Value) -> Vec<Argument> {
    let Value::Object(map) = input else {
        // Upstream's fallback for arguments that are not an object
        // (`:6478-6494`).
        return vec![Argument {
            name: "arguments".to_string(),
            value: input.to_string(),
            text: false,
        }];
    };
    let declared: Vec<&str> = Registry::builtin()
        .spec(tool)
        .map(|spec| {
            spec.input_schema()
                .properties
                .iter()
                .map(|property| property.name)
                .collect()
        })
        .unwrap_or_default();
    let mut names: Vec<&String> = map
        .keys()
        .filter(|name| declared.contains(&name.as_str()))
        .collect();
    names.sort_by_key(|name| declared.iter().position(|declared| declared == name));
    names.extend(map.keys().filter(|name| !declared.contains(&name.as_str())));
    names
        .into_iter()
        .map(|name| {
            let value = &map[name];
            let (value, text) = match value {
                Value::String(text) => (
                    text.clone(),
                    crate::tools::question::terminal_safe(text).len() == text.len()
                        && !text.contains('\u{061c}'),
                ),
                other => (other.to_string(), false),
            };
            Argument {
                name: name.clone(),
                value: wrap::expand_tabs(&value).into_owned(),
                text,
            }
        })
        .collect()
}

/// What a tool returned, as this screen shows it.
fn result(tool: &str, output: &str) -> Detail {
    if tool == "terminal" {
        if let Some((output, status)) = command_result(output) {
            return Detail::Command { output, status };
        }
    }
    Detail::Result(bounded(&content_for_display(output)))
}

/// A command's output out of the frame `terminal` reports it in
/// (`crate::tools::terminal`'s `Outcome::into_result`): the streams with the
/// tool's escaping undone, each bounded and then read as fx's decoder reads it
/// ([`command_stream`]), stdout before stderr, and the status when it was
/// not a clean exit -- upstream's `exit code N` and `signal N` rows
/// (`appendCommandProcessPresentation`, `:6765-6795`). Its tabs are kept, as
/// fx keeps them (`Decoder.consumeByte`, `command_output_content.zig:
/// 119-122@481104fd`), for the row to draw to the screen's stops.
///
/// `None` for anything not in that frame -- a refusal, a timeout, a
/// cancellation -- which is then shown as the text it is.
fn command_result(output: &str) -> Option<(String, Option<String>)> {
    let rest = output.strip_prefix("<command>")?;
    let (_, rest) = rest.split_once("</command>\n<cwd>")?;
    let (_, rest) = rest.split_once("</cwd>\n")?;
    let (status, rest) = if let Some(rest) = rest.strip_prefix("<timed_out/>\n") {
        // One xfx killed at its deadline: upstream's `timed out` row
        // (`fx-timeout-40x120-live-ctrl-o`).
        (Some("timed out".to_string()), rest)
    } else if let Some(rest) = rest.strip_prefix("<exit_code>") {
        let (code, rest) = rest.split_once("</exit_code>\n")?;
        let code: i32 = code.parse().ok()?;
        ((code != 0).then(|| format!("exit code {code}")), rest)
    } else if let Some(rest) = rest.strip_prefix("<session_id>") {
        // One that was still running when its call came back: upstream adds no
        // row for that, the call's own already says it
        // (captured on fx v0.0.21).
        let (_, rest) = rest.split_once("</session_id>\n<running_ms>")?;
        let (_, rest) = rest.split_once("</running_ms>\n")?;
        (None, rest)
    } else {
        let rest = rest.strip_prefix("<signal>")?;
        let (signal, rest) = rest.split_once("</signal>\n")?;
        let signal: i32 = signal.parse().ok()?;
        (Some(format!("signal {signal}")), rest)
    };
    let rest = rest.strip_prefix("<stdout>\n")?;
    let (stdout, rest) = rest.split_once("</stdout>\n<stderr>\n")?;
    let (stderr, _) = rest.split_once("</stderr>")?;
    let mut text = String::new();
    for stream in [stdout, stderr] {
        text.push_str(&command_stream(&bounded(&unframed(stream))));
    }
    let text = text.strip_suffix('\n').unwrap_or(&text).to_string();
    Some((text, status))
}

/// The most of one escape sequence fx's decoder keeps to write back when the
/// sequence never ends (`Decoder.escape_bytes`, `command_output_content.zig:
/// 57@481104fd`).
const ESCAPE_KEPT_BYTES: usize = 64;

/// One of a command's streams as fx v0.0.16's decoder makes it presentable
/// (`Decoder`, `command_output_content.zig:52-282@481104fd`), before a byte of
/// it is measured or bounded:
///
/// * an escape sequence is dropped whole -- a CSI to its final byte, an OSC
///   to its `BEL` or `ESC \`, `ESC` and one byte in `@`..`_` (`:196-253`);
///   one a control interrupts, or the stream ends inside, is written back
///   instead, its controls as `\xNN` and `...` after it when it ran past
///   [`ESCAPE_KEPT_BYTES`] (`flushIncompleteEscape`, `:264-275`); an `ESC`
///   before anything else is written back and the byte after it read again
///   (`:212-219`);
/// * a carriage return before a line feed ends the line with it, one before
///   anything else starts the line again (`replaceLine`, `:86-95`), and one
///   that ends the stream is dropped (`finish`, `:68-72`);
/// * a tab and printable ASCII are themselves, any other C0 control or `DEL`
///   is `\xNN`, a C1 control `\u{00NN}` (`:113-176`), and everything else is
///   itself -- [`detail_spelled`] names what fx leaves there.
///
/// fx works on bytes and names each one outside valid UTF-8 `\xNN`; a stream
/// here is already text (`terminal` decodes its bytes lossily), and an escape
/// kept past its last whole character is cut on that character rather than
/// inside it.
fn command_stream(raw: &str) -> String {
    // fx's `EscapeState` (`:29-35`).
    #[derive(PartialEq)]
    enum EscapeState {
        None,
        Escape,
        Csi,
        Osc,
        OscEscape,
    }
    struct Decoder {
        out: String,
        line_start: usize,
        pending_cr: bool,
        state: EscapeState,
        kept: String,
        overflow: bool,
    }
    impl Decoder {
        fn byte_escape(&mut self, character: char) {
            use std::fmt::Write as _;
            let _ = write!(self.out, "\\x{:02x}", u32::from(character));
        }
        /// `recordEscapeByte` (`:255-262`): the sequence's first
        /// [`ESCAPE_KEPT_BYTES`], then nothing -- once it has overflowed, a
        /// shorter character after it is not kept either. A character is kept
        /// whole or not at all, where fx keeps bytes: one that would straddle
        /// the 64th byte ends what is kept one character early.
        fn keep(&mut self, character: char) {
            if self.overflow {
                return;
            }
            if self.kept.len() + character.len_utf8() <= ESCAPE_KEPT_BYTES {
                self.kept.push(character);
            } else {
                self.overflow = true;
            }
        }
        fn reset(&mut self) {
            self.state = EscapeState::None;
            self.kept.clear();
            self.overflow = false;
        }
        fn flush_incomplete(&mut self) {
            let kept = std::mem::take(&mut self.kept);
            for character in kept.chars() {
                if character < ' ' || character == '\u{7f}' {
                    self.byte_escape(character);
                } else {
                    self.out.push(character);
                }
            }
            if self.overflow {
                self.out.push_str("...");
            }
            self.reset();
        }
        /// `consumeEscapeByte`: whether `character` was the sequence's.
        fn escape(&mut self, character: char) -> bool {
            match self.state {
                EscapeState::None => false,
                EscapeState::Escape => match character {
                    '[' => {
                        self.keep(character);
                        self.state = EscapeState::Csi;
                        true
                    }
                    ']' => {
                        self.keep(character);
                        self.state = EscapeState::Osc;
                        true
                    }
                    '\u{40}'..='\u{5f}' => {
                        self.reset();
                        true
                    }
                    _ => {
                        self.flush_incomplete();
                        false
                    }
                },
                EscapeState::Csi => {
                    self.keep(character);
                    if ('\u{40}'..='\u{7e}').contains(&character) {
                        self.reset();
                    } else if character < ' ' || character == '\u{7f}' {
                        self.flush_incomplete();
                    }
                    true
                }
                EscapeState::Osc => {
                    self.keep(character);
                    if character == '\u{7}' {
                        self.reset();
                    } else if character == '\u{1b}' {
                        self.state = EscapeState::OscEscape;
                    }
                    true
                }
                EscapeState::OscEscape => {
                    self.keep(character);
                    if character == '\\' {
                        self.reset();
                    } else if character != '\u{1b}' {
                        self.state = EscapeState::Osc;
                    }
                    true
                }
            }
        }
        /// `consumeByte`, a character at a time.
        fn consume(&mut self, character: char) {
            if self.escape(character) {
                return;
            }
            if self.pending_cr {
                self.pending_cr = false;
                if character == '\n' {
                    self.out.push('\n');
                    self.line_start = self.out.len();
                    return;
                }
                self.out.truncate(self.line_start);
            }
            match character {
                '\u{1b}' => {
                    self.state = EscapeState::Escape;
                    self.kept.clear();
                    self.overflow = false;
                    self.keep(character);
                }
                '\r' => self.pending_cr = true,
                '\n' => {
                    self.out.push('\n');
                    self.line_start = self.out.len();
                }
                '\t' | ' '..='\u{7e}' => self.out.push(character),
                '\u{80}'..='\u{9f}' => {
                    use std::fmt::Write as _;
                    let _ = write!(self.out, "\\u{{{:04x}}}", u32::from(character));
                }
                _ if character < ' ' || character == '\u{7f}' => self.byte_escape(character),
                _ => self.out.push(character),
            }
        }
    }
    let mut decoder = Decoder {
        out: String::with_capacity(raw.len()),
        line_start: 0,
        pending_cr: false,
        state: EscapeState::None,
        kept: String::new(),
        overflow: false,
    };
    for character in raw.chars() {
        decoder.consume(character);
    }
    // `finish`.
    decoder.pending_cr = false;
    if decoder.state != EscapeState::None {
        decoder.flush_incomplete();
    }
    decoder.out
}

/// `terminal`'s escaping undone (`framed`: `&`, `<`, `>`).
fn unframed(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// A result with the `<path>`/`<content>` envelope `read_file` wraps a file in
/// taken off, and its tabs made the four cells upstream paints them as
/// (`tool_result_display.contentForDisplay`; `TerminalSafeIndentedWriter`,
/// `full_transcript_screen.zig:4986-5033`). Anything not in that shape is
/// itself.
fn content_for_display(output: &str) -> String {
    let unwrapped = (|| {
        let mut rest = output;
        if let Some(after) = rest.strip_prefix("<path>") {
            let (_, after) = after.split_once("</path>")?;
            rest = after.trim_start_matches(['\r', '\n']);
        }
        let rest = rest
            .strip_prefix("<content>")?
            .trim_start_matches(['\r', '\n']);
        let rest = rest.strip_suffix("</content>")?;
        Some(rest.trim_end_matches(['\r', '\n']))
    })()
    .unwrap_or(output);
    wrap::expand_tabs(unwrapped).into_owned()
}

/// `text`, or the two ends of one longer than [`RESULT_BYTES`] and a line
/// between them saying how much more the log holds.
fn bounded(text: &str) -> String {
    if text.len() <= RESULT_BYTES {
        return text.to_string();
    }
    HeadTail::of(text.as_bytes(), RESULT_BYTES).fitted(RESULT_BYTES, |kept| {
        format!(
            "{}\n\u{2026} {} more bytes are in the session's log\n{}",
            kept.head, kept.omitted, kept.tail
        )
    })
}

/// The session's journal, with what this screen needs of it handed to the UI
/// as it is written down.
///
/// Stands where the recorder stood (`super::worker`'s `run_turn`): every
/// record goes to the journal first, untouched and unconditionally, and only
/// then are its [`details`] sent. **Best effort**, as every hand-over to the
/// UI here is: the log is the record and this is a view of it, so a detail the
/// UI could not be given -- a cancelled turn, a UI that is gone -- costs the
/// view and nothing else.
pub(crate) struct Teed<'a> {
    journal: &'a mut dyn TurnJournal,
    /// What a request's line calls the provider the turn asks.
    provider: &'static str,
    events: Sender<UiEvent>,
    cancel: CancellationToken,
}

impl<'a> Teed<'a> {
    pub(crate) fn new(
        journal: &'a mut dyn TurnJournal,
        provider: &'static str,
        events: Sender<UiEvent>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            journal,
            provider,
            events,
            cancel,
        }
    }
}

impl Teed<'_> {
    /// Hands one detail to the UI, and says whether it could.
    ///
    /// Through the same door every event takes ([`bridge::send_ui`]), waiting
    /// for a permit the way the event sink does: the journal is as
    /// synchronous a seam as that one.
    fn hand_over(&self, call_id: String, detail: Detail) -> bool {
        bridge::park_on(bridge::send_ui(
            &self.events,
            &self.cancel,
            UiEvent::ToolDetail { call_id, detail },
        ))
        .is_ok()
    }
}

impl TurnJournal for Teed<'_> {
    fn record(&mut self, event: SessionEvent) {
        let details = details(&event);
        let opens = matches!(event, SessionEvent::UserMessage { .. });
        self.journal.record(event);
        if opens {
            let sent = bridge::send_ui(&self.events, &self.cancel, UiEvent::Recorded);
            let _ = bridge::park_on(sent);
        }
        for (call_id, detail) in details {
            if !self.hand_over(call_id, detail) {
                return;
            }
        }
    }

    /// Nothing for the log, which never keeps one; the change goes to the
    /// screen alone.
    fn change_made(&mut self, call_id: &str, change: &ApprovalDiff) {
        self.journal.change_made(call_id, change);
        self.hand_over(call_id.to_string(), Detail::Change(change.clone()));
    }

    /// The screen's account of the call, after the result whose detail it
    /// replaces: a stopped command's output and the signal it died of.
    fn presented(&mut self, call_id: &str, tool: &str, text: &str) {
        self.journal.presented(call_id, tool, text);
        self.hand_over(call_id.to_string(), result(tool, text));
    }

    /// A stopped turn's too, whose token refuses every other event: the
    /// screen goes on showing the turn.
    fn called(&mut self, call: &ModelCall) {
        self.journal.called(call);
        let event = UiEvent::Called(ModelCall {
            provider: self.provider.to_string(),
            ..call.clone()
        });
        if self.cancel.is_cancelled() {
            bridge::try_send_terminal(&self.events, event);
        } else {
            let _ = bridge::park_on(bridge::send_ui(&self.events, &self.cancel, event));
        }
    }

    /// The log's alone: a prompt's images are on its card already.
    fn attach_images(&mut self, images: &[crate::image::Image]) -> Option<std::path::PathBuf> {
        self.journal.attach_images(images)
    }

    fn attach_tool_images(&mut self, call_id: &str, images: &[crate::image::ToolImage]) {
        self.journal.attach_tool_images(call_id, images);
    }

    fn state(&self) -> Option<&crate::session::DurableState> {
        self.journal.state()
    }
}

// ---------------------------------------------------------------------------
// the record
// ---------------------------------------------------------------------------

/// One thing that was recorded, and when.
struct Entry {
    /// Its id on a page: unlike its place, never another entry's.
    id: usize,
    at_ms: i64,
    body: Body,
    /// Moved on by every change to [`Self::body`], so a layout of the old one
    /// is never taken for a layout of the new.
    revision: u64,
    /// The rows this entry was laid out as last, and for what.
    drawn: RefCell<Option<(Key, Rc<Rows>)>>,
}

/// What a layout depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    cols: u16,
    palette: Palette,
    revision: u64,
    /// When what stands above it happened: a line names its day only when
    /// that was another one.
    before_ms: Option<i64>,
}

enum Body {
    Prompt(String),
    /// One run of the answer's prose the presenter completed, as the document
    /// was given it (only [`markdown::Event::Text`]), laid out at the
    /// screen's width when drawn: upstream's assistant entry.
    Response(Vec<markdown::Event>),
    /// A code block, a table or a rule the presenter completed: an entry of
    /// its own, as upstream's store appends each (`appendAssistantTableOwned`,
    /// `appendAssistantCodeBlockOwned`, `appendAssistantThematicRule`,
    /// `store.zig:2955-3075@481104fd`).
    Structure(markdown::Event),
    Notice(Notice),
    /// A notice only this screen shows.
    Record(Notice),
    /// A request to a model.
    Called(ModelCall),
    Usage(String),
    /// Rows the document was given already laid out -- a cancelled turn's line
    /// (`super::shell`'s `cancelled_line`) -- each with what the document
    /// recorded it as, and the mode they were drawn in, so a theme report
    /// recolours them here as it does there.
    Block(Vec<(String, DocumentRow)>, Mode),
    /// A question batch that was answered, laid out at the screen's width when
    /// drawn (`super::question`'s `resolution_rows`). One a resumed session
    /// replays is its call's entry too, and carries what the call has under
    /// it.
    Answered(Vec<SavedAnswer>, Option<Box<Call>>),
    /// Boxed: a call carries its arguments and its result, and a record of
    /// one-line notices should not be as wide as that.
    Tool(Box<Call>),
    /// The change a call made: under whatever was there when it was made, as
    /// upstream's diff is an entry of its own.
    Change(ApprovalDiff),
}

/// One tool call, as the transcript's group shows it and as the journal
/// recorded it.
struct Call {
    id: String,
    shown: Shown,
    state: State,
    arguments: Vec<CallArgument>,
    result: Option<Detail>,
    /// The change it made, until it has settled and the change has an entry
    /// of its own.
    change: Option<ApprovalDiff>,
    /// Whether it made one: its arguments only say what it was asked to be.
    changed: bool,
    /// Drawn from a resumed session's log rather than run
    /// ([`FullTranscript::replay`]).
    replayed: bool,
}

/// One of a call's arguments as this screen keeps it: `name: value` once, the
/// value as the channel spelled it, and its rows as they were last wrapped.
///
/// The rows are the argument's own: a call's arguments are replaced only by a
/// new set ([`Detail::Arguments`]), which comes with rows of its own, so rows
/// wrapped for one text are never taken for another's.
struct CallArgument {
    /// `name: value`.
    line: Rc<str>,
    /// Where the value begins in [`Self::line`].
    value_at: usize,
    /// [`Argument::text`].
    text: bool,
    /// Its rows at the width they were last wrapped for, unpainted
    /// ([`FullTranscript::argument_rows`]).
    wrapped: RefCell<Option<Rc<Indented>>>,
}

impl CallArgument {
    fn of(argument: &Argument) -> Self {
        Self {
            line: Rc::from(format!("{}: {}", argument.name, argument.value)),
            value_at: argument.name.len() + 2,
            text: argument.text,
            wrapped: RefCell::default(),
        }
    }

    fn name(&self) -> &str {
        &self.line[..self.value_at - 2]
    }

    fn value(&self) -> &str {
        &self.line[self.value_at..]
    }
}

/// Text under a call's line as [`indented`] wraps it, before it is painted:
/// each row a range of the text, so a theme switch, which changes only a row's
/// colours, paints the rows again ([`Self::row`]) and wraps nothing, and a row
/// is painted only when it is shown.
struct Indented {
    text: Rc<str>,
    cols: u16,
    rows: Vec<IndentedRow>,
    /// Each tab's byte offset in [`Self::text`] and the cells the wrap gave it
    /// ([`super::prose::literal_layout`]).
    tabs: Vec<(usize, usize)>,
}

/// One row of an [`Indented`]: a range of its text, empty for a line with
/// nothing on it.
#[derive(Debug, Clone, Copy)]
struct IndentedRow {
    start: usize,
    end: usize,
}

impl Indented {
    /// `text[..len]` wrapped under [`DETAIL`] at `cols`.
    fn new(text: Rc<str>, len: usize, cols: u16) -> Self {
        let indent = wrap::width(DETAIL);
        let width = cols.saturating_sub(indent).max(1);
        let mut rows = Vec::new();
        let mut tabs = Vec::new();
        let mut base = 0usize;
        for line in text[..len].split('\n') {
            let at = base;
            base += line.len() + 1;
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                rows.push(IndentedRow { start: at, end: at });
                continue;
            }
            // A command's tab, as the spaces to the screen's next stop, the
            // indent included ([`super::prose::literal_layout`]).
            let (laid, line_tabs) = super::prose::literal_layout(line, width, indent);
            rows.extend(laid.into_iter().map(|row| IndentedRow {
                start: at + row.start,
                end: at + row.end,
            }));
            tabs.extend(line_tabs.into_iter().map(|(tab, cells)| (at + tab, cells)));
        }
        // Held as long as the layout is, so held at their count: an argument
        // of megabytes is a hundred thousand rows and more, laid line by line
        // into vectors the growth leaves larger than what they hold.
        rows.shrink_to_fit();
        tabs.shrink_to_fit();
        Self {
            text,
            cols,
            rows,
            tabs,
        }
    }

    fn len(&self) -> usize {
        self.rows.len()
    }

    /// Row `index` painted in `palette`, cut to what the indent leaves.
    fn row(&self, index: usize, palette: Palette) -> String {
        let IndentedRow { start, end } = self.rows[index];
        let width = self.cols.saturating_sub(wrap::width(DETAIL)).max(1);
        let row = wrap::Row {
            start,
            end,
            width: 0,
        };
        let piece = super::prose::literal_piece(&self.text, row, &self.tabs);
        grey(
            clip(piece.trim_end_matches([' ', '\n']), width),
            self.cols,
            palette,
        )
    }
}

/// `text` under a call's line: the indent and the text in the dim grey.
fn grey(text: &str, cols: u16, palette: Palette) -> String {
    let row = format!("{DETAIL}{text}");
    format!("{}{}{}", palette.dim(), clip(&row, cols), palette.reset())
}

/// One entry's rows as they were laid out: runs of them, so an entry laid out
/// again when its call settles copies none of its arguments, and an argument's
/// rows are painted only when shown.
#[derive(Default)]
struct Rows {
    runs: Vec<Run>,
    len: usize,
}

enum Run {
    /// Rows this entry wrote.
    Own(Vec<String>),
    /// An argument's rows, painted in the palette the entry is laid out in.
    Indented(Rc<Indented>, Palette),
}

impl Run {
    fn len(&self) -> usize {
        match self {
            Run::Own(rows) => rows.len(),
            Run::Indented(rows, _) => rows.len(),
        }
    }

    fn row(&self, index: usize) -> std::borrow::Cow<'_, str> {
        match self {
            Run::Own(rows) => rows[index].as_str().into(),
            Run::Indented(rows, palette) => rows.row(index, *palette).into(),
        }
    }
}

impl Rows {
    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, row: String) {
        self.len += 1;
        if let Some(Run::Own(rows)) = self.runs.last_mut() {
            rows.push(row);
        } else {
            self.runs.push(Run::Own(vec![row]));
        }
    }

    fn extend(&mut self, rows: impl IntoIterator<Item = String>) {
        for row in rows {
            self.push(row);
        }
    }

    fn run(&mut self, run: Run) {
        let len = run.len();
        if len > 0 {
            self.len += len;
            self.runs.push(run);
        }
    }

    /// Rows `from..to`, painted, onto `out`.
    fn copy(&self, from: usize, to: usize, out: &mut Vec<String>) {
        let mut at = 0usize;
        for run in &self.runs {
            let len = run.len();
            let (lo, hi) = (from.max(at), to.min(at + len));
            for index in lo..hi {
                out.push(run.row(index - at).into_owned());
            }
            at += len;
            if at >= to {
                break;
            }
        }
    }

    /// Every row, painted.
    fn to_vec(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.len);
        self.copy(0, self.len, &mut out);
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// The model has written it and it has not begun
    /// ([`FullTranscript::tool_written`]).
    Written,
    Running,
    Finished {
        ok: bool,
        detail: String,
        outcome: Outcome,
        changes: Option<LineChanges>,
    },
    /// Still running when its turn ended (`super::shell`'s `settle_group`).
    Cancelled,
}

/// What arrived for a call before its row did.
#[derive(Default)]
struct Pending {
    arguments: Option<Vec<Argument>>,
    result: Option<Detail>,
    change: Option<ApprovalDiff>,
    at_ms: Option<i64>,
}

/// The conversation as this session recorded it, and the screen it is shown on
/// while that screen is up.
pub(crate) struct FullTranscript {
    clock: fn() -> i64,
    /// The time new entries are stamped with instead of the clock's: a
    /// resumed turn's, while it is replayed ([`Self::stamp_with`]).
    stamp: Option<i64>,
    /// Whether the calls drawn now are a resumed session's ([`Self::replay`]).
    replaying: bool,
    /// Whether the document opened with the welcome line, which upstream's
    /// screen shows first and without a header.
    welcome: bool,
    entries: Vec<Entry>,
    /// How many entries there ever were, which their ids count.
    recorded: usize,
    /// Which entry each call is.
    calls: HashMap<String, usize>,
    pending: HashMap<String, Pending>,
    /// The requests that settled while the presenter still held the end of
    /// what they wrote ([`Self::hold`]).
    held: Vec<ModelCall>,
    revision: u64,
    view: Option<View>,
    /// How many entries were laid out: what a frame of the record costs, for
    /// the tests.
    #[cfg(test)]
    laid: Cell<usize>,
    /// How many times one of a call's arguments was wrapped into its rows.
    #[cfg(test)]
    arguments_wrapped: Cell<usize>,
}

/// The screen, while it is up.
struct View {
    /// Where the reader is ([`position`]).
    reading: Cell<Reading>,
    /// The page the screen was last drawn from: what it was laid out for, and
    /// where each entry starts on it.
    page: RefCell<Option<Page>>,
}

/// One page as it was measured.
struct Page {
    cols: u16,
    /// [`FullTranscript::revision`] when it was laid out: any change to the
    /// record moves it on, so a different one is a rebuilt page.
    revision: u64,
    items: Vec<ItemRow>,
}

/// The page the screen shows now, and the first of its rows on screen.
struct Selected {
    offset: usize,
    total: usize,
    items: Vec<ItemRow>,
}

impl View {
    fn at_tail() -> Self {
        Self {
            reading: Cell::new(Reading::default()),
            page: RefCell::new(None),
        }
    }

    /// Where the screen stands on the page as it is now, `viewport` rows at a
    /// time.
    ///
    /// A page that rebuilt since the last one -- anything recorded, or a
    /// width it was not laid out at -- has the reading position pinned to the
    /// entry it showed on the last page first, and found on this one
    /// (upstream pins it on each page it installs, `presentationForRebuiltPage`,
    /// `transcript/runtime.zig:11584-11590@481104fd`, and selects on the page
    /// it measures, `selectProjectionViewportOffset`, `:11647-11660`). A
    /// screen at the tail follows it; rows added under a screen that is not
    /// leave it where it is. Asked by the paint and by a keystroke alike, so a
    /// key pressed between a change and the frame that would show it moves
    /// from where the reader really is.
    fn select(
        &self,
        record: &FullTranscript,
        cols: u16,
        viewport: usize,
        palette: Palette,
    ) -> Selected {
        let (total, items) = record.measure(cols, palette);
        let mut reading = self.reading.get();
        if let Some(page) = self.page.borrow().as_ref() {
            if page.cols != cols || page.revision != record.revision {
                reading = reading.pin_reading_position(&page.items);
            }
        }
        let (reading, offset) = reading.select_visual_offset(total, viewport, &items);
        self.reading.set(reading);
        *self.page.borrow_mut() = Some(Page {
            cols,
            revision: record.revision,
            items: items.clone(),
        });
        Selected {
            offset,
            total,
            items,
        }
    }
}

/// What a keystroke did to the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Close it.
    Close,
    /// The rows it shows moved.
    Moved,
    /// A key the screen binds, that changed nothing here: an arrow past an
    /// end, Left, Right, a redraw.
    Held,
    /// A key the screen does not bind. Upstream hands it on to its composer
    /// (`app_input_runtime.zig:973-994`), and so does the shell.
    Unbound,
}

impl Default for FullTranscript {
    fn default() -> Self {
        Self::with_clock(system_now_ms)
    }
}

impl FullTranscript {
    fn with_clock(clock: fn() -> i64) -> Self {
        Self {
            clock,
            stamp: None,
            replaying: false,
            welcome: false,
            entries: Vec::new(),
            recorded: WELCOME,
            calls: HashMap::new(),
            pending: HashMap::new(),
            held: Vec::new(),
            revision: 0,
            view: None,
            #[cfg(test)]
            laid: Cell::default(),
            #[cfg(test)]
            arguments_wrapped: Cell::default(),
        }
    }

    fn push(&mut self, body: Body) {
        self.insert(self.entries.len(), body);
    }

    /// Records `body` last, as of `at_ms` when that is known.
    fn push_at(&mut self, at_ms: Option<i64>, body: Body) {
        self.push(body);
        if let (Some(at_ms), Some(entry)) = (at_ms, self.entries.last_mut()) {
            entry.at_ms = at_ms;
        }
    }

    /// Records `body` ahead of entry `at`.
    fn insert(&mut self, at: usize, body: Body) {
        self.revision += 1;
        self.recorded += 1;
        let entry = Entry {
            id: self.recorded,
            at_ms: self.stamp.unwrap_or_else(self.clock),
            body,
            revision: self.revision,
            drawn: RefCell::new(None),
        };
        self.entries.insert(at, entry);
        for place in self.calls.values_mut().filter(|place| **place >= at) {
            *place += 1;
        }
    }

    /// The entry at `at` changed.
    fn touch(&mut self, at: usize) {
        self.revision += 1;
        if let Some(entry) = self.entries.get_mut(at) {
            entry.revision = self.revision;
        }
    }

    /// Stamps what is recorded from here with `at_ms` rather than the clock,
    /// or with the clock again for `None`: a resumed session's turns carry
    /// the times the log has for them, as upstream's replay sets each one's
    /// (`setCreatedAtMs`, `app_session_runtime.zig:4753-4810`, through
    /// `ResumeProjection.setCreatedAtMs`, `resume_projection.zig:76-78`).
    pub(crate) fn stamp_with(&mut self, at_ms: Option<i64>) {
        self.stamp = at_ms;
    }

    /// Whether the calls drawn from here are a resumed session's, replayed
    /// from its log rather than run: upstream's replay hands each one the
    /// output the log kept, a file change's included ([`Call::replayed`]).
    pub(crate) fn replay(&mut self, replaying: bool) {
        self.replaying = replaying;
    }

    /// Whether what is recorded now is a session's replay ([`Self::replay`]).
    pub(crate) fn replaying(&self) -> bool {
        self.replaying
    }

    /// A notice shown here and nowhere else (`visibility = .full_only`).
    pub(crate) fn full_detail(&mut self, notice: Notice) {
        self.push(Body::Record(notice));
    }

    /// A request has settled while the presenter holds the end of what it
    /// wrote: its line comes under that, when the document is given it
    /// ([`Self::answer_over`]).
    pub(crate) fn hold(&mut self, call: ModelCall) {
        self.held.push(call);
    }

    /// The presenter holds nothing any more.
    pub(crate) fn answer_over(&mut self) {
        for call in std::mem::take(&mut self.held) {
            self.called(call);
        }
    }

    /// A request to a model has settled, or gone again after it failed.
    ///
    /// Its line goes above the calls the reply was still writing, which began
    /// after it, and above the line of the stop that ended it, wherever the
    /// record has got to (`appendFullOnlyNoticeAtomic`, `store.zig`). Stamped
    /// with its own time.
    pub(crate) fn called(&mut self, call: ModelCall) {
        let above = |entry: &Entry| match &entry.body {
            Body::Tool(other) => other.state == State::Written,
            Body::Block(..) => call.end == CallEnd::Stopped,
            _ => false,
        };
        let under = self.entries.iter().rposition(|entry| !above(entry));
        let at = under.map_or(0, |last| last + 1);
        let at_ms = call.at_ms;
        self.insert(at, Body::Called(call));
        self.entries[at].at_ms = at_ms;
    }

    /// The document opened with the welcome line.
    pub(crate) fn welcome(&mut self) {
        self.welcome = true;
    }

    /// A card: what the user submitted.
    pub(crate) fn prompt(&mut self, text: &str) {
        self.push(Body::Prompt(text.to_string()));
    }

    /// Something the answer's presenter completed and the document was
    /// given (`super::shell`'s `present`).
    ///
    /// One entry per run of it between other entries, as upstream's assistant
    /// entry holds what its presenter gave it. What the presenter is still
    /// holding -- a line whose end has not arrived -- is in no entry yet, so a
    /// notice that lands meanwhile is an entry of its own **before** that
    /// line, which goes on, whole, in the entry after it: upstream's order,
    /// whose notice is appended beside the presenter and asks it for nothing
    /// (`store.zig:1343-1390`, `fx-fulltranscript-notice-40x120-full-top`).
    /// Prose that is only line breaks opens none, for the reason the document
    /// writes none for it (`super::shell`'s `write_prose`) -- unless a block is
    /// the entry before it.
    ///
    /// A code block, a table or a rule is an entry of its own
    /// ([`Body::Structure`]), and the prose after one opens a run of its own,
    /// line breaks alone included: upstream's store opens a new assistant
    /// entry, stamped then, on the first chunk that finds no assistant entry
    /// at its tail, and the rest of the text joins it (`tailAssistantSegments`,
    /// `commitAssistantStreamChunkFast`, `store.zig:3088-3150@481104fd`). So
    /// the text after a block is of the moment the first of it came -- the
    /// blank line under a closing fence, often -- and a run that is only line
    /// breaks lays out as nothing (`renderedBlockHasContent`,
    /// `transcript_blocks.zig:2114`).
    pub(crate) fn presented(&mut self, event: &markdown::Event) {
        self.revision += 1;
        let revision = self.revision;
        let text = matches!(event, markdown::Event::Text(_));
        match self.entries.last_mut() {
            Some(Entry {
                body: Body::Response(events),
                revision: entry,
                ..
            }) if text => {
                events.push(event.clone());
                *entry = revision;
                return;
            }
            Some(Entry {
                body: Body::Structure(_),
                ..
            }) if text => {}
            _ if matches!(event, markdown::Event::Text(text) if text.trim().is_empty()) => {
                return;
            }
            _ => {}
        }
        self.push(if text {
            Body::Response(vec![event.clone()])
        } else {
            Body::Structure(event.clone())
        });
    }

    /// Answer text through a presenter of its own, completed, as the shell's
    /// presents a whole answer.
    #[cfg(test)]
    pub(crate) fn answer(&mut self, text: &str) {
        let mut processor = markdown::MarkdownProcessor::with_styles(markdown::ansi::Styles::new(
            markdown::theme::builtin(false),
        ));
        for event in processor.feed(text) {
            self.presented(&event);
        }
        for event in processor.finish() {
            self.presented(&event);
        }
    }

    pub(crate) fn notice(&mut self, notice: &Notice) {
        self.push(Body::Notice(notice.clone()));
    }

    /// Rows laid out already: a cancelled turn's line.
    pub(crate) fn block(&mut self, rows: &[(String, DocumentRow)], drawn_in: Mode) {
        self.push(Body::Block(rows.to_vec(), drawn_in));
    }

    /// A question batch that was answered: `call`'s, when a resumed session
    /// replays it, whose entry this is then too. A live one's call has a line
    /// of its own.
    pub(crate) fn answered(&mut self, call: Option<&str>, answers: &[SavedAnswer]) {
        let (asked, at_ms) = call
            .map(|id| self.new_call(id, &ASK_USER_QUESTION.shown(&Value::Null)))
            .map_or((None, None), |(call, at_ms)| (Some(Box::new(call)), at_ms));
        self.push_at(at_ms, Body::Answered(answers.to_vec(), asked));
    }

    /// The half of an answer that stands last is taken back: the whole of it
    /// comes next, in its place.
    pub(crate) fn take_back(&mut self) {
        let answer = |entry: &Entry| matches!(entry.body, Body::Response(_) | Body::Structure(_));
        // Above the lines of the requests that failed since.
        let Some(last) = self
            .entries
            .iter()
            .rposition(|entry| !matches!(entry.body, Body::Called(_)))
            .filter(|last| answer(&self.entries[*last]))
        else {
            return;
        };
        let first = self.entries[..last]
            .iter()
            .rposition(|entry| !answer(entry))
            .map_or(0, |above| above + 1);
        self.remove(first..last + 1);
    }

    /// Drops the entries in `range`, none of them a call that began.
    fn remove(&mut self, range: std::ops::Range<usize>) {
        self.revision += 1;
        self.calls.retain(|_, place| !range.contains(place));
        for place in self.calls.values_mut().filter(|place| **place >= range.end) {
            *place -= range.len();
        }
        self.entries.drain(range);
    }

    /// The turn's summary under its answer.
    pub(crate) fn usage(&mut self, line: &str) {
        self.push(Body::Usage(line.to_string()));
    }

    /// The model has written a call that has not begun. A question has no line
    /// until it is over, and that one is under the calls written with it.
    pub(crate) fn tool_written(&mut self, id: &str, shown: &Shown) {
        if shown.presentation.activity != Activity::Ask {
            self.tool(id, shown, State::Written);
        }
    }

    /// The calls that have not begun are not going to: the reply that wrote
    /// them is not used.
    pub(crate) fn tools_unwritten(&mut self) {
        let written =
            |entry: &Entry| matches!(&entry.body, Body::Tool(call) if call.state == State::Written);
        while let Some(at) = self.entries.iter().rposition(written) {
            self.remove(at..at + 1);
        }
    }

    /// A call began: in its row when the model was seen writing it, and in one
    /// of its own otherwise.
    pub(crate) fn tool_started(&mut self, id: &str, shown: &Shown) {
        self.tool(id, shown, State::Running);
    }

    fn tool(&mut self, id: &str, shown: &Shown, state: State) {
        let written = self.calls.get(id).copied().filter(|at| {
            matches!(&self.entries[*at].body, Body::Tool(call) if call.state == State::Written)
        });
        let Some(at) = written else {
            let (mut call, stamp) = self.new_call(id, shown);
            call.state = state;
            self.push_at(stamp, Body::Tool(Box::new(call)));
            self.calls.insert(id.to_string(), self.entries.len() - 1);
            return;
        };
        let now = (self.clock)();
        let entry = &mut self.entries[at];
        entry.at_ms = now;
        if let Body::Tool(call) = &mut entry.body {
            call.shown = shown.clone();
            call.state = state;
        }
        self.touch(at);
    }

    /// A question batch that came back with no answers: its call's line, which
    /// a resumed session has only now.
    pub(crate) fn asked(&mut self, id: &str) {
        let shown = ASK_USER_QUESTION.shown(&Value::Null);
        if !self.calls.contains_key(id) {
            self.tool_started(id, &shown);
        }
        self.change_call(id, |call| {
            if call.state == State::Running {
                call.state = State::Finished {
                    ok: true,
                    detail: String::new(),
                    outcome: Outcome::Finished,
                    changes: None,
                };
            }
        });
    }

    /// `id`'s call, with whatever came for it before its entry did, and its
    /// time when that is the log's.
    fn new_call(&mut self, id: &str, shown: &Shown) -> (Call, Option<i64>) {
        let pending = self.pending.remove(id).unwrap_or_default();
        let call = Call {
            id: id.to_string(),
            shown: shown.clone(),
            state: State::Running,
            arguments: pending
                .arguments
                .iter()
                .flatten()
                .map(CallArgument::of)
                .collect(),
            result: pending.result,
            change: pending.change,
            changed: false,
            replayed: self.replaying,
        };
        (call, pending.at_ms)
    }

    /// A call's row settled.
    pub(crate) fn tool_finished(&mut self, id: &str, finished: &super::toolgroup::Finished) {
        self.change_call(id, |call| {
            if call.state == State::Running {
                call.state = State::Finished {
                    ok: finished.ok,
                    detail: finished.reason.clone().unwrap_or_default(),
                    outcome: finished.outcome,
                    changes: finished.changes,
                };
            }
        });
    }

    /// Whatever was still running was stopped: a turn that ended, or a
    /// question escaped out of.
    pub(crate) fn settle(&mut self) {
        let running: Vec<String> = self
            .entries
            .iter()
            .filter_map(|entry| match &entry.body {
                Body::Tool(call) if matches!(call.state, State::Written | State::Running) => {
                    Some(call.id.clone())
                }
                _ => None,
            })
            .collect();
        for id in running {
            self.change_call(&id, |call| call.state = State::Cancelled);
        }
    }

    /// The turn is over: its calls are settled, and nothing more will arrive
    /// for one that has not got a row.
    pub(crate) fn turn_over(&mut self) {
        self.settle();
        // A detail for a call that never got a row is about a call that never
        // ran -- the rest of a step the turn abandoned -- and nothing will ask
        // for it now.
        self.pending.clear();
    }

    /// What the journal recorded of a call that the document is not told.
    pub(crate) fn observe(&mut self, event: &UiEvent) {
        if let UiEvent::ToolDetail { call_id, detail } = event {
            match detail {
                Detail::Arguments(arguments) => self.attach(
                    call_id,
                    |call| call.arguments = arguments.iter().map(CallArgument::of).collect(),
                    |pending| pending.arguments = Some(arguments.clone()),
                ),
                Detail::Change(change) => self.attach(
                    call_id,
                    |call| call.change = Some(change.clone()),
                    |pending| pending.change = Some(change.clone()),
                ),
                Detail::At(at_ms) => {
                    self.pending.entry(call_id.clone()).or_default().at_ms = Some(*at_ms);
                }
                result => self.attach(
                    call_id,
                    |call| call.result = Some(result.clone()),
                    |pending| pending.result = Some(result.clone()),
                ),
            }
        }
    }

    /// Gives `id`'s call what arrived for it, or keeps it for the call's row.
    fn attach(
        &mut self,
        id: &str,
        to_call: impl FnOnce(&mut Call),
        to_pending: impl FnOnce(&mut Pending),
    ) {
        if self.calls.contains_key(id) {
            self.change_call(id, to_call);
        } else {
            to_pending(self.pending.entry(id.to_string()).or_default());
        }
    }

    fn change_call(&mut self, id: &str, change: impl FnOnce(&mut Call)) {
        let Some(&at) = self.calls.get(id) else {
            return;
        };
        let Body::Tool(call) = &mut self.entries[at].body else {
            return;
        };
        change(call);
        let settled = !matches!(call.state, State::Written | State::Running);
        let made = if settled { call.change.take() } else { None };
        call.changed |= made.is_some();
        let replayed = call.replayed;
        self.touch(at);
        if let Some(made) = made {
            // Where the document had got to when it was made, which a replay,
            // call by call, has right under the call.
            let under = if replayed { at + 1 } else { self.entries.len() };
            self.insert(under, Body::Change(made));
        }
    }

    // -----------------------------------------------------------------------
    // the screen
    // -----------------------------------------------------------------------

    pub(crate) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    /// Opens the screen at the tail.
    pub(crate) fn open(&mut self) {
        self.view = Some(View::at_tail());
    }

    pub(crate) fn close(&mut self) {
        self.view = None;
    }

    /// The first row of the page the screen shows on a terminal `rows` tall,
    /// as [`Self::key`] measures it; `None` while it is closed. For the
    /// cases that assert a key scrolled it, or did not.
    #[cfg(test)]
    pub(crate) fn offset(&self, cols: u16, rows: u16, palette: Palette) -> Option<usize> {
        let view = self.view.as_ref()?;
        let page = viewport(rows).max(1);
        Some(view.select(self, cols, page, palette).offset)
    }

    /// What one keystroke does while the screen is up: upstream's key map
    /// (`keyForAction`/`routeKey`, `input_full_transcript_runtime.zig:147-198`)
    /// and nothing more -- Ctrl-O, Escape and Ctrl-C close, the page keys
    /// page, Up and Down move three rows, Left, Right and a redraw are held.
    /// Home, End and everything else are [`Reply::Unbound`].
    ///
    /// `rows` is the terminal's height: a page is the rows the screen shows
    /// (`fullTranscriptPageRows`, `transcript/runtime.zig:6882-6888`).
    pub(crate) fn key(&self, action: Action, cols: u16, rows: u16, palette: Palette) -> Reply {
        let Some(view) = &self.view else {
            return Reply::Unbound;
        };
        // How far one key moves the screen, up (toward the head) or down
        // (upstream's `scroll`, then the selection its next frame makes).
        let moved = |up: bool, rows_moved: Option<usize>| {
            let page = viewport(rows).max(1);
            let now = view.select(self, cols, page, palette);
            let step = rows_moved.unwrap_or(page);
            let (reading, offset) = view
                .reading
                .get()
                .scroll(up, step)
                .select_visual_offset(now.total, page, &now.items);
            view.reading.set(reading);
            if offset == now.offset {
                Reply::Held
            } else {
                Reply::Moved
            }
        };
        match action {
            Action::ToggleTranscript | Action::Escape | Action::Cancel => Reply::Close,
            Action::PageUp => moved(true, None),
            Action::PageDown => moved(false, None),
            Action::Up => moved(true, Some(ARROW_ROWS)),
            Action::Down => moved(false, Some(ARROW_ROWS)),
            Action::Left | Action::Right | Action::Redraw => Reply::Held,
            _ => Reply::Unbound,
        }
    }

    /// The whole screen, top first: exactly `rows` rows, none wider than
    /// `cols`. `note` is what the hint row would say at its right end, which
    /// the keys' row says here (`addStatusNote`, `input_presentation.zig`).
    pub(crate) fn rows(
        &self,
        cols: u16,
        rows: u16,
        palette: Palette,
        note: Option<&StatusNote>,
    ) -> Vec<String> {
        let shows = viewport(rows);
        let (start, total) = match &self.view {
            Some(view) => {
                let selected = view.select(self, cols, shows, palette);
                (selected.offset, selected.total)
            }
            None => {
                let total = self.measure(cols, palette).0;
                (total.saturating_sub(shows), total)
            }
        };
        let shown = total.saturating_sub(start).min(shows);
        let mut screen = self.window(start, shown, cols, palette);
        // The keys take the last row, and the blank one over them is the next
        // to go on a screen too short for all of it.
        let height = usize::from(rows);
        if height > shows {
            screen.resize(height - 1, String::new());
            let keys = ellipsized(KEYS, cols.saturating_sub(2));
            let keys = format!("  {}{keys}{}", palette.statusline(), palette.reset());
            screen.push(match note {
                Some(note) => note.beside(clip(&keys, cols).to_string(), cols, false, palette),
                None => clip(&keys, cols).to_string(),
            });
        } else {
            screen.resize(height, String::new());
        }
        screen
    }

    /// Where the caret goes, which is hidden here: the keys' row, as
    /// [`super::frame::Band::enter_alternate`] takes it.
    pub(crate) fn caret(&self, rows: u16) -> (u16, u16) {
        (rows.max(1), 0)
    }

    /// How many rows the whole record lays out as at this width, and where
    /// each entry starts among them.
    ///
    /// An entry starts below the blank row that parts it from the one above
    /// (`renderEntriesForFullPresentationInterruptible`, `before_entry` after
    /// the separator, `transcript_blocks.zig`), and one that lays out as
    /// nothing starts nowhere: a reader on the blank row under the entry above
    /// reads that entry. Those are the line breaks an answer ends on after a
    /// block, a question on its way to an answer, and a file change while it
    /// runs ([`Call::visible`]).
    fn measure(&self, cols: u16, palette: Palette) -> (usize, Vec<ItemRow>) {
        let mut items = Vec::with_capacity(1 + self.entries.len());
        let mut total = 0;
        if self.welcome {
            items.push(ItemRow {
                id: WELCOME,
                row: 0,
            });
            total = 1;
        }
        for (entry, apart, rows) in self.laid_out(cols, palette) {
            total += usize::from(apart && total > 0);
            items.push(ItemRow {
                id: entry.id,
                row: total,
            });
            total += rows.len();
        }
        (total, items)
    }

    /// `count` rows of the record from row `start`, laid out at `cols`.
    ///
    /// Walks the entries' cached layouts and copies only the rows the screen
    /// shows, so a long session costs the screen what fits on it -- and paints
    /// only those of a call's arguments.
    fn window(&self, start: usize, count: usize, cols: u16, palette: Palette) -> Vec<String> {
        let end = start + count;
        let mut out = Vec::with_capacity(count);
        let mut at = 0usize;
        let take = |row: &str, at: &mut usize, out: &mut Vec<String>| {
            if *at >= start && *at < end {
                out.push(row.to_string());
            }
            *at += 1;
        };
        if self.welcome {
            take(
                &ellipsized(&super::shell::welcome_line(palette), cols),
                &mut at,
                &mut out,
            );
        }
        for (_, apart, rows) in self.laid_out(cols, palette) {
            if at >= end {
                break;
            }
            if apart && at > 0 {
                take("", &mut at, &mut out);
            }
            rows.copy(start.saturating_sub(at), end.saturating_sub(at), &mut out);
            at += rows.len();
        }
        out
    }

    /// Every row of the record at `cols` in `palette`, through the caches the
    /// screen lays it out with, and without asking the screen where it is.
    #[cfg(test)]
    pub(crate) fn all_rows(&self, cols: u16, palette: Palette) -> Vec<String> {
        let (total, _) = self.measure(cols, palette);
        self.window(0, total, cols, palette)
    }

    /// Every entry that lays out as something, in order, with its rows and
    /// whether a blank one parts it from the entry above: all but the line of a
    /// request, which stands right under the text it wrote.
    fn laid_out(
        &self,
        cols: u16,
        palette: Palette,
    ) -> impl Iterator<Item = (&Entry, bool, Rc<Rows>)> {
        let (mut before_ms, mut under_answer) = (None, false);
        self.entries.iter().filter_map(move |entry| {
            let rows = self.entry_rows(entry, cols, palette, before_ms);
            if entry.at_ms > 0 {
                before_ms = Some(entry.at_ms);
            }
            if rows.is_empty() {
                return None;
            }
            let attached =
                under_answer && matches!(&entry.body, Body::Called(call) if call::attaches(call));
            under_answer = matches!(entry.body, Body::Response(_) | Body::Structure(_));
            Some((entry, !attached, rows))
        })
    }

    /// One entry's rows, from its cache when that is still the layout of what
    /// it says now. `before_ms` is when what stands above it happened.
    fn entry_rows(
        &self,
        entry: &Entry,
        cols: u16,
        palette: Palette,
        before_ms: Option<i64>,
    ) -> Rc<Rows> {
        let key = Key {
            cols,
            palette,
            revision: entry.revision,
            before_ms,
        };
        if let Some((drawn, rows)) = entry.drawn.borrow().as_ref() {
            if *drawn == key {
                return Rc::clone(rows);
            }
        }
        #[cfg(test)]
        self.laid.set(self.laid.get() + 1);
        let time = call::clock(entry.at_ms, before_ms);
        let rows = Rc::new(self.lay_out(entry, cols, palette, time.as_deref()));
        *entry.drawn.borrow_mut() = Some((key, Rc::clone(&rows)));
        rows
    }

    /// What one entry says, laid out at `cols`, with `time` where it shows
    /// one.
    fn lay_out(&self, entry: &Entry, cols: u16, palette: Palette, time: Option<&str>) -> Rows {
        let written = |rows: Vec<String>| {
            let mut out = Rows::default();
            out.extend(rows);
            out
        };
        match &entry.body {
            // A prompt's row is a frame's here, and written with the anchor
            // after a glyph with a variation selector: named, as an answer's
            // are (`p5-ctrlo-wider-inline-fam` `ctrlo`). `/trace` lists what
            // was typed. Under it the day and the time it was sent
            // (`appendPromptTime`).
            Body::Prompt(text) => {
                let mut rows = written(card(&drawn_wider_named(text), cols, palette));
                let sent = time.and_then(|_| call::dated(entry.at_ms));
                rows.extend(sent.iter().flat_map(|sent| led("", sent, cols, palette)));
                rows
            }
            Body::Response(events) => written(answer(events, cols, palette)),
            Body::Structure(event) => written(answer(std::slice::from_ref(event), cols, palette)),
            Body::Notice(notice) | Body::Record(notice) => {
                let lead = lead(notice.tone == Tone::Error, time);
                let said = drawn_wider_named(notice.said());
                let topic = notice.label();
                let gap = if topic.is_empty() { "" } else { " " };
                written(led(&lead, &format!("{topic}{gap}{said}"), cols, palette))
            }
            Body::Called(call) => {
                let lead = lead(call::is_error(call), time);
                written(led(&lead, &call::text(call), cols, palette))
            }
            // Its totals, in the document's words, after the moment they were
            // counted (`appendTurnTotals`).
            Body::Usage(line) => {
                let time = time.map_or(String::new(), |time| format!("{time} \u{b7} "));
                written(led(
                    &format!("Turn \u{b7} {time}"),
                    line.trim(),
                    cols,
                    palette,
                ))
            }
            Body::Tool(call) => self.tool_rows(call, cols, palette, time),
            Body::Change(change) => written(diff_rows(change, cols, palette)),
            Body::Answered(answers, call) => {
                let mut rows = written(
                    super::question::resolution_rows(answers, cols, &palette)
                        .into_iter()
                        .map(|(row, _)| row)
                        .collect(),
                );
                if let Some(call) = call {
                    self.detail_rows(call, "", cols, palette, time, &mut rows);
                }
                rows
            }
            // Rows written at the width of the moment; one wider than this
            // screen runs on to the next row, as upstream's row walker lets
            // it. In the palette now in force: upstream rewrites a cancelled
            // turn's line through its token table on a theme switch
            // (`retintEntriesForTheme`, `store.zig:3722-3777`,
            // `themeOwnsRawEntry` `:3802-3814`@481104fd), as a report recolours
            // the document's rows (`super::transcript`'s `recoloured`).
            Body::Block(rows, drawn_in) => written(
                rows.iter()
                    .flat_map(|(row, kind)| {
                        if *drawn_in == palette.mode {
                            run_on(row, cols)
                        } else {
                            run_on(&recoloured(row, *kind, palette), cols)
                        }
                    })
                    .collect(),
            ),
        }
    }

    /// The record as `/trace` lists it (`crate::trace::Entry`): what the
    /// document was given, in its order, and apart from it the requests to a
    /// model ([`call::reported`]) -- each laid out at `cols`, without the times,
    /// which the report says itself, and with no colour.
    ///
    /// Laid out afresh rather than through [`Self::entry_rows`], whose cache is
    /// the screen's: a report at its own width must not leave the screen a
    /// layout it would take for one of its own. The welcome line and what only
    /// this screen shows are left out: the report says those itself.
    pub(crate) fn traced(
        &self,
        cols: u16,
        palette: Palette,
    ) -> (Vec<crate::trace::Entry>, Vec<crate::trace::Entry>) {
        let plain = |rows: Vec<String>| rows.iter().map(|row| unpainted(row)).collect();
        let mut timeline = Vec::new();
        let mut requests = Vec::new();
        for entry in &self.entries {
            // Upstream's names for its own entries (`writeTranscriptTimeline`,
            // `app_commands.zig:2675-2690@481104fd`), where xfx has one of the
            // same kind -- an answer's block among them, an entry of its own
            // there as here; a prompt is what was typed, as upstream's `user`
            // entry is, rather than the card it was drawn as.
            let (kind, rows) = match &entry.body {
                Body::Record(_) => continue,
                Body::Called(call) => {
                    requests.push(traced_call(call, cols, palette));
                    continue;
                }
                Body::Prompt(text) => ("user", text.lines().map(str::to_string).collect()),
                Body::Notice(notice) => {
                    ("semantic notice", plain(notice_rows(notice, cols, palette)))
                }
                Body::Usage(text) => ("raw", plain(line(text, Role::Dim, cols, palette))),
                body => {
                    let kind = match body {
                        Body::Response(_) => "assistant",
                        Body::Structure(markdown::Event::Table(_)) => "assistant table",
                        Body::Structure(markdown::Event::CodeBlock(_)) => "assistant code block",
                        Body::Structure(markdown::Event::ThematicRule) => "assistant thematic rule",
                        // Never made: `presented` keeps prose in a `Response`.
                        Body::Structure(markdown::Event::Text(_)) => "assistant",
                        Body::Tool(_) => "tool",
                        // A block: a question's resolution or a cancelled
                        // turn's line, raw entries upstream
                        // (`.question_resolution`, `.turn_cancellation`).
                        _ => "raw",
                    };
                    (
                        kind,
                        plain(self.lay_out(entry, cols, palette, None).to_vec()),
                    )
                }
            };
            timeline.push(crate::trace::Entry {
                at_ms: entry.at_ms,
                kind,
                rows,
                problem: matches!(&entry.body, Body::Notice(notice)
                    if matches!(notice.tone, Tone::Error | Tone::Warning)),
            });
        }
        (timeline, requests)
    }

    /// `argument`'s rows at `cols`, unpainted: wrapped once for the width, from
    /// the argument's own cache after that. A call that settles and a theme
    /// switch leave them as they were; a resize wraps them again, and a call's
    /// new arguments come with no rows ([`CallArgument`]).
    ///
    /// Without the one break the argument may end on: upstream wraps an
    /// argument's text short of it (`full_transcript_screen.zig:6381-6383`),
    /// so `content: …\n` is no row of its own.
    fn argument_rows(&self, argument: &CallArgument, cols: u16) -> Rc<Indented> {
        let mut kept = argument.wrapped.borrow_mut();
        if let Some(wrapped) = kept.as_ref() {
            if wrapped.cols == cols {
                return Rc::clone(wrapped);
            }
        }
        // This cache's hold on the old width's rows goes before the new ones
        // are wrapped. The entry's last layout (`Entry::drawn`) still holds
        // them until `entry_rows` replaces it, right after: while a resize is
        // laid out, two widths' rows are held, then one.
        *kept = None;
        let line = &argument.line;
        let len = line.strip_suffix('\n').unwrap_or(line).len();
        #[cfg(test)]
        self.arguments_wrapped.set(self.arguments_wrapped.get() + 1);
        let wrapped = Rc::new(Indented::new(Rc::clone(line), len, cols));
        *kept = Some(Rc::clone(&wrapped));
        wrapped
    }

    /// A call's rows: its own line, wrapped rather than cut, then what is under
    /// it ([`Self::detail_rows`]). Nothing at all for a call the document draws
    /// no row for ([`Call::visible`]).
    fn tool_rows(&self, call: &Call, cols: u16, palette: Palette, time: Option<&str>) -> Rows {
        let mut rows = Rows::default();
        if !call.visible() {
            return rows;
        }
        let line = call.line(palette);
        rows.extend(tool_status::wrap(&line, cols, DETAIL));
        self.detail_rows(call, &unpainted(&line), cols, palette, time, &mut rows);
        rows
    }

    /// What is under a call's `line` (`appendDetailContent`,
    /// `full_transcript_screen.zig`): what it was called with, when, and what
    /// it returned. One that made a change says no more of what it was asked
    /// to change, and one that has not begun says when alone.
    fn detail_rows(
        &self,
        call: &Call,
        line: &str,
        cols: u16,
        palette: Palette,
        time: Option<&str>,
        rows: &mut Rows,
    ) {
        if !call.changed && call.state != State::Written {
            for argument in &call.arguments {
                let value = argument.value();
                let exec = call.shown.presentation.activity == Activity::Command
                    && argument.name() == "action"
                    && value == "exec";
                if exec || (argument.text && shows(line, value)) {
                    continue;
                }
                rows.run(Run::Indented(self.argument_rows(argument, cols), palette));
            }
        }
        rows.extend(time.map(|time| grey(time, cols, palette)));
        match &call.result {
            Some(Detail::Command { output, status }) => {
                if !output.is_empty() {
                    rows.extend(indented(output, cols, palette));
                }
                // A stopped one's line says that it was stopped.
                if let Some(status) = status.as_ref().filter(|_| call.state != State::Cancelled) {
                    rows.extend(indented(status, cols, palette));
                }
            }
            Some(Detail::Result(text)) if !text.is_empty() && call.reports_its_result() => {
                // A result's last break ends its last row, and the line the
                // detail is closed with after it is a blank one
                // (`appendDetailContent`: a stored result leaves
                // `ends_with_newline` false) -- a glob's list is followed by
                // two blank rows.
                let body = text.strip_suffix('\n');
                rows.extend(literal(body.unwrap_or(text), cols, palette));
                if body.is_some() {
                    rows.push(String::new());
                }
            }
            _ => {}
        }
    }
}

/// A request made beside the turns -- a title's -- as `/trace` lists it, or
/// nothing for one that never left or was stopped.
pub(crate) fn network_record(
    provider: &str,
    model: &str,
    elapsed_ms: u64,
    settled: &Result<Completion, ProviderError>,
) -> Option<Notice> {
    let call = crate::agent::call::settled(model, elapsed_ms, Some(settled))
        .filter(|call| call.end != CallEnd::Stopped)?;
    Some(call::reported(&ModelCall {
        provider: provider.to_string(),
        ..call
    }))
}

/// `call` as `/trace` lists a turn's request, a failed one with the provider's
/// own words, which the screen has no room for.
fn traced_call(call: &ModelCall, cols: u16, palette: Palette) -> crate::trace::Entry {
    let mut notice = call::reported(call);
    if let CallEnd::Failed {
        detail: Some(detail),
        ..
    } = &call.end
    {
        notice.body.push_str(&format!("\n{detail}"));
    }
    crate::trace::Entry {
        at_ms: call.at_ms,
        kind: "semantic notice",
        rows: notice_rows(&notice, cols, palette)
            .iter()
            .map(|row| unpainted(row))
            .collect(),
        problem: notice.tone == Tone::Warning,
    }
}

/// What a grey line says before its words: `Error` first for one, then when.
fn lead(error: bool, time: Option<&str>) -> String {
    let error = if error { "Error \u{b7} " } else { "" };
    let time = time.map_or(String::new(), |time| format!("{time} \u{b7} "));
    format!("{error}{time}")
}

/// Whether `row` is the day and the time under a prompt.
#[cfg(test)]
pub(crate) fn is_dated(row: &str) -> bool {
    let words: Vec<&str> = row.split_whitespace().collect();
    row.starts_with("  ")
        && matches!(words[..], [month, day, time] if month.len() == 3
            && day.parse::<u8>().is_ok()
            && time.len() == 8
            && time.split(':').all(|part| part.len() == 2 && part.parse::<u8>().is_ok()))
}

/// `text` as grey lines, the first after `lead` in the answer's column and the
/// others under it, each word-wrapped (`appendNoticeLines`, `appendGrayRows`).
fn led(lead: &str, text: &str, cols: u16, palette: Palette) -> Vec<String> {
    let mut rows = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        let line = match index {
            0 => format!("  {lead}{line}"),
            _ => format!("{DETAIL}{line}"),
        };
        rows.extend(
            tool_status::wrap(&line, cols, DETAIL)
                .into_iter()
                .map(|row| {
                    let row = clip(&row, cols);
                    format!("{}{row}{}", palette.dim(), palette.reset())
                }),
        );
    }
    rows
}

/// Whether a call's line shows `value` as a word of its own on its first row
/// of text: a short value turns up inside a long command by chance
/// (`containsIgnoringSgr`, `full_transcript_screen.zig`).
fn shows(line: &str, value: &str) -> bool {
    let line = line.split(['\n', '\r']).next().unwrap_or_default();
    // The line's own mark that it was cut is nothing the model wrote, and the
    // blanks it ends on are nothing it shows.
    let line = line.strip_suffix("...").unwrap_or(line).trim_end();
    let bytes = line.as_bytes();
    let word = |at: Option<usize>| {
        at.and_then(|at| bytes.get(at))
            .is_some_and(u8::is_ascii_alphanumeric)
    };
    !value.is_empty()
        && line
            .match_indices(value)
            .any(|(at, _)| !word(at.checked_sub(1)) && !word(Some(at + value.len())))
}

impl Call {
    /// The call's own line, whole: what its row in the document leaves out
    /// ([`ToolGroup::expanded`]).
    fn line(&self, palette: Palette) -> String {
        if self.shown.presentation.activity == Activity::Ask {
            return super::question::asked_row(&palette);
        }
        let mut alone = ToolGroup::default();
        match &self.state {
            State::Written => alone.prepare(self.id.clone(), self.shown.clone()),
            _ => alone.start(self.id.clone(), self.shown.clone()),
        }
        match &self.state {
            State::Finished {
                ok,
                detail,
                outcome,
                changes,
            } => {
                let finished = super::toolgroup::Finished {
                    ok: *ok,
                    outcome: *outcome,
                    changes: *changes,
                    // What a saved call returned is under it, reason and all,
                    // and its line does not say it too
                    // (`fx-resume-tools-40x120-ctrl-o`).
                    reason: Some(detail.clone())
                        .filter(|reason| !reason.is_empty() && !self.replayed),
                    file: None,
                };
                alone.finish(&self.id, finished);
            }
            State::Cancelled => {
                alone.cancel_running();
            }
            State::Written | State::Running => {}
        }
        alone.expanded(palette).pop().unwrap_or_default()
    }

    /// Whether what the tool said back is shown under the call.
    ///
    /// Not for a file change that was made, refused by the user or stopped:
    /// its row already says which (`Edited a.txt +1 / -1`, `Denied file`), and
    /// what it changed is the diff -- upstream shows a change's arguments or
    /// its diff and never a sentence about it (`fx-approvals-cc-40x120-full`,
    /// `fx-fulltranscript-40x120-full`). A change the tool itself refused
    /// keeps its reason, as a failed read does.
    ///
    /// A change made in a resumed session's log keeps what the tool said
    /// too, above its diff: upstream's replay hands every call the output
    /// the log kept (`attachHistoricalToolDetailResolved`,
    /// `transcript/runtime.zig:5762-5829`), where its live one gets none for
    /// a change -- `fx-resume-tools-40x120-ctrl-o-up1` against
    /// `-live-ctrl-o-up1`. A refused one still has nothing: its output is the
    /// refusal, which that replay drops (`permission_denied`, `:5774`).
    fn reports_its_result(&self) -> bool {
        let changes_a_file = matches!(
            self.shown.presentation.activity,
            Activity::Write | Activity::Edit
        );
        !changes_a_file
            || matches!(
                self.state,
                State::Finished {
                    ok: false,
                    outcome: Outcome::Finished,
                    ..
                }
            )
            || (self.replayed && matches!(self.state, State::Finished { ok: true, .. }))
    }

    /// Whether the call has a line yet: a question has one once it is answered,
    /// and a file change that may be waiting for an answer about it none.
    fn visible(&self) -> bool {
        let waits = matches!(
            self.shown.presentation.activity,
            Activity::Ask | Activity::Write | Activity::Edit
        );
        !waits || !matches!(self.state, State::Written | State::Running)
    }
}

/// How many rows of the record a screen of `rows` shows: all but the keys and
/// the blank row over them, and one at least.
fn viewport(rows: u16) -> usize {
    let height = usize::from(rows);
    height.saturating_sub(FOOTER_ROWS).max(height.min(1))
}

// ---------------------------------------------------------------------------
// laying entries out
// ---------------------------------------------------------------------------

/// `text` without the colour sequences in it.
pub(crate) fn unpainted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(len) = super::pacer::escape_at(rest) {
            rest = &rest[len..];
            continue;
        }
        let mut characters = rest.chars();
        if let Some(character) = characters.next() {
            out.push(character);
        }
        rest = characters.as_str();
    }
    out
}

/// Literal detail under a call's line (`wrapLiteralToolOutput`,
/// `assistant_wrap.zig:548-579`; `appendTerminalSafeToolOutputInterruptible`,
/// `full_transcript_screen.zig`): every row [`DETAIL`] and the text in the dim
/// grey, wrapped to what the indent leaves.
///
/// Wrapped by upstream's assistant wrap in its literal form
/// ([`super::prose::literal_drawn`]): no word is left alone on a line's last
/// row, and no markdown is read into the text.
///
/// Wrapped and painted at once; an argument's rows are wrapped once and
/// painted when shown ([`Indented`], [`FullTranscript::argument_rows`]) -- the
/// same rows.
fn indented(text: &str, cols: u16, palette: Palette) -> Vec<String> {
    let wrapped = Indented::new(Rc::from(text), text.len(), cols);
    (0..wrapped.len())
        .map(|index| wrapped.row(index, palette))
        .collect()
}

/// A tool's result as upstream's full transcript writes a stored one
/// (`appendStoredResultContent`, through `appendWithSoftWrapPrefix`,
/// `full_transcript_screen.zig`): each line behind the indent, and a line too
/// long for the screen broken at its last column, mid-word, with the indent
/// repeated -- not word by word as [`indented`] breaks an argument.
fn literal(text: &str, cols: u16, palette: Palette) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let room = cols.saturating_sub(wrap::width(DETAIL)).max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        let mut piece = String::new();
        let mut used = 0u16;
        for cluster in line.graphemes(true) {
            let width = wrap::width(cluster);
            if used + width > room && !piece.is_empty() {
                rows.push(grey(&piece, cols, palette));
                piece.clear();
                used = 0;
            }
            piece.push_str(cluster);
            used += width;
        }
        rows.push(grey(&piece, cols, palette));
    }
    rows
}

/// A row written at another width, laid out at `cols` as upstream's row walker
/// lays out a static row (`ProjectionRowWalker.appendWithSoftWrapPrefix`,
/// `full_transcript_screen.zig:3968-4039@481104fd`): every character where it
/// is, and one whose cells would pass the last column on the next row, as a
/// terminal wraps it -- no indent, mid-word. The walker writes the row as one
/// stream, so what it has switched on is still on past the wrap; here each
/// row is a row of its own, so a row that runs on is closed and the next
/// reopens it (`super::pacer::SgrState`, the frame's own model of a row's
/// colours). A row that fits is the row as it is.
fn run_on(row: &str, cols: u16) -> Vec<String> {
    if wrap::width(row) <= cols || cols == 0 {
        return vec![row.to_string()];
    }
    let reset = "\u{1b}[0m";
    let mut rows = Vec::new();
    let mut pen = super::pacer::SgrState::default();
    let mut piece = String::new();
    let mut used = 0u16;
    let mut rest = row;
    while !rest.is_empty() {
        if let Some(len) = super::pacer::escape_at(rest) {
            pen.observe(&rest[..len]);
            piece.push_str(&rest[..len]);
            rest = &rest[len..];
            continue;
        }
        let Some(cluster) = wrap::first_cluster(rest) else {
            break;
        };
        rest = &rest[cluster.len()..];
        let width = wrap::cluster_width(cluster);
        if width > 0 && used + width > cols && used > 0 {
            piece.push_str(reset);
            rows.push(std::mem::take(&mut piece));
            piece.push_str(&pen.reopen());
            used = 0;
        }
        piece.push_str(cluster);
        used += width;
    }
    rows.push(piece);
    rows
}

/// A change as upstream's transcript shows one under its call
/// (`appendDiffRenderLine`, `diff.zig:1250-1276@481104fd`): `  │ N ± text`,
/// the changed lines in the diff grey and the rest in the dim one --
/// monochrome, as upstream's markers are until a theme is pinned
/// (`render.zig:93-105`).
///
/// **A line's text is a file's, and it is written as fx v0.0.16 writes it**
/// (9db199e4): read back from the permission boundary's spelling
/// ([`unspelled`]) and spelled again with fx's own forms
/// ([`terminal_safe_line`], `appendTerminalSafeLine`,
/// `text_utils.zig:419-442@481104fd`, from `diff.zig:1273@481104fd`), so the
/// row is fx's byte for byte and nothing in it is a byte a terminal acts on.
/// A tab is fx's too: fx hands the terminal the tab, which moves to the next
/// stop over cells it leaves unwritten; this screen places rows cell by cell,
/// so it writes those cells, unstyled, as the terminal leaves them
/// ([`walked`]).
///
/// **A line too long for the screen goes on under its gutter**, as fx's
/// Ctrl-O screen reflows it (`reflowDiffBlock`/`reflowDiffRow`,
/// `src/ui/render_engine/transcript_blocks.zig:720-797@481104fd`, for the
/// diff at `full_transcript_screen.zig:5917@481104fd`; the same at
/// c1db9191): each further row `  │ ` in the row's colour, blanks under the
/// number and the sign -- the widest number's columns, every number padded
/// to them as fx pads it (`appendDiffLineNumber`, `diff.zig:1316-1329`) --
/// the text in the column it started in ([`reflowed`] says where it is cut).
/// Then each row is laid out as fx's row walker lays out a static one
/// ([`walked`]): what still passes the margin -- a tab's cells, which the
/// reflow counted as none, or the prefix on a screen narrower than it --
/// runs on to the next row with no gutter, and a tab goes to the next stop
/// of the row it is on, run on or not. A row with no line number (the elided
/// run, a notice), or whose number leaves the screen no column, is not
/// reflowed (`diffPrefix`, `:659-695`; `:783`) and is only walked.
///
/// The review keeps xfx's own spelling (`approval_view::tamed` over
/// `bounded_diff_side`): it is the screen a change is decided on, and fx's
/// forms there would show a change of a carriage return as no change at all
/// (`scripts/fxcap/parity-ledger.toml`, `review-diff-spelling`).
fn diff_rows(diff: &ApprovalDiff, cols: u16, palette: Palette) -> Vec<String> {
    let review = Review::of_diff(diff);
    let width = review
        .lines
        .iter()
        .filter_map(|line| match line {
            ReviewLine::Context(number, _)
            | ReviewLine::Added(number, _)
            | ReviewLine::Removed(number, _) => Some(*number),
            _ => None,
        })
        .max()
        .unwrap_or(1)
        .to_string()
        .len();
    let reset = palette.reset();
    // `  │ `, the number, a space, the sign, a space.
    let start = 4 + width + 3;
    // The text's cells on a row, where the number leaves the screen any.
    let room = u16::try_from(start)
        .ok()
        .and_then(|start| cols.checked_sub(start))
        .filter(|room| *room > 0);
    // What stands in front of a continuation's text: the gutter, then
    // blanks where the number and the sign were.
    let under = format!("  \u{2502} {:1$}", "", start - 4);
    review
        .lines
        .iter()
        .flat_map(|line| {
            let file = |text: &str| terminal_safe_line(&unspelled(text));
            let (style, number, sign, text) = match line {
                ReviewLine::Context(number, text) => {
                    (palette.dim(), number.to_string(), ' ', file(text))
                }
                ReviewLine::Added(number, text) => {
                    (palette.diff(), number.to_string(), '+', file(text))
                }
                ReviewLine::Removed(number, text) => {
                    (palette.diff(), number.to_string(), '-', file(text))
                }
                ReviewLine::Elided(count) => (
                    palette.dim(),
                    String::new(),
                    ' ',
                    format!("{count} unchanged lines \u{22ef}"),
                ),
                ReviewLine::Notice(text) => {
                    (palette.dim(), String::new(), ' ', (*text).to_string())
                }
            };
            let pieces = match room {
                Some(room) if !number.is_empty() => reflowed(&text, room),
                _ => vec![text],
            };
            let head = format!("  \u{2502} {number:>width$} {sign} ");
            pieces
                .iter()
                .enumerate()
                .flat_map(|(index, piece)| {
                    let head = if index == 0 { &head } else { &under };
                    walked(&format!("{head}{piece}"), cols, style, reset)
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// One cell of a row [`walked`] lays out: a cluster, or a blank a tab moved
/// over, and the cells it takes.
struct WalkedCell {
    text: String,
    cells: u16,
    styled: bool,
}

impl WalkedCell {
    fn blank() -> Self {
        Self {
            text: " ".into(),
            cells: 1,
            styled: false,
        }
    }
}

/// One row of a change, `row` its prefix and a piece of its text, laid out
/// at `cols` as fx's row walker lays out a static row
/// (`ProjectionRowWalker.appendWithSoftWrapPrefix`,
/// `full_transcript_screen.zig:3972-4031@481104fd`, with no prefix, `:3848`),
/// a column at a time from the left edge:
///
/// * **A character whose cells would pass the last column** starts the next
///   row, at its column 1 (`shouldWrapAt`, `:4019-4022`).
/// * **What takes no cells** moves no column. It is mostly part of the
///   cluster before it ([`wrap::first_cluster`]), but a character that UAX
///   #29 counts as a control ends a grapheme cluster (GB4, GB5), so a mark
///   or a selector after one is a cluster of its own: after a tab, or after
///   one [`terminal_safe_line`] writes as itself, such as the soft hyphen
///   U+00AD. After such a character it is kept, a cell of no width after
///   that character's cell -- the same text the frame segments again and
///   measures the same way. **Right after a tab** it is dropped: fx writes
///   it where its column is, and its screen does not draw it, whether the
///   tab moved the column or not (`p5-transcript-diffwrap2` lines 15-19:
///   `…k1Z`, `…meZ`, `p      q` for a U+FE0F or a U+0301 after the tab;
///   `t́      u` for one before it). Kept, it would stand in the row text
///   right after the character before the tab, and the frame, which
///   segments the row again, would measure the two as one cluster (`1`
///   U+FE0F two cells) and cut the row's last cell.
/// * **A tab** moves to the next stop of eight of the row it is on -- a row
///   run on included, counted from that row's column -- and at most to the
///   last column (`nextTabStopColumn`, `display_width.zig:292-300@481104fd`,
///   at `:4004-4006`), over cells left blank and unstyled, as the terminal
///   leaves the cells fx's tab moves over. A tab never starts a row.
/// * **A tab on a row already full** moves back onto its last column
///   (`nextTabStopColumn` gives `cols` for a column at or past it), and the
///   next character, if it fits there, is written over the row's last cell
///   (`p5-transcript-diffwrap2`: `…cZ`, then `W`); over the right half of a
///   wide character, which leaves that character's left cell blank and
///   unstyled, as fx's screen shows it (`…i Z`). That character of the line
///   is not on Ctrl-O, as on fx; the review, the screen a change is decided
///   on, wraps the line whole (`approval_view`). A wide character after
///   such a tab does not fit and starts the next row, the last cell kept.
///
/// Every row opens in `style` and ends in `reset`; a tab's blanks are
/// written between `reset` and `style`.
fn walked(row: &str, cols: u16, style: &str, reset: &str) -> Vec<String> {
    if cols == 0 {
        return vec![format!("{style}{row}{reset}")];
    }
    let mut rows: Vec<Vec<WalkedCell>> = Vec::new();
    let mut cells: Vec<WalkedCell> = Vec::new();
    // fx's one-based column: where the next character goes.
    let mut column = 1u16;
    // Whether the last cluster was a tab, with no character after it yet.
    let mut after_tab = false;
    let mut rest = row;
    while let Some(cluster) = wrap::first_cluster(rest) {
        rest = &rest[cluster.len()..];
        if cluster == "\t" {
            let stop = if column >= cols {
                cols
            } else {
                ((column - 1) / 8 + 1)
                    .saturating_mul(8)
                    .saturating_add(1)
                    .min(cols)
            };
            cells.extend((column..stop).map(|_| WalkedCell::blank()));
            column = stop;
            after_tab = true;
            continue;
        }
        let width = wrap::cluster_width(cluster);
        if width == 0 {
            // A cluster of its own only after a character UAX #29 counts as
            // a control: dropped after a tab, kept after any other (U+00AD).
            if !after_tab {
                cells.push(WalkedCell {
                    text: cluster.into(),
                    cells: 0,
                    styled: true,
                });
            }
            continue;
        }
        after_tab = false;
        if u32::from(column) + u32::from(width) - 1 > u32::from(cols) {
            rows.push(std::mem::take(&mut cells));
            column = 1;
        }
        // What already stands at or past `column` -- only ever the row's last
        // cell, after a tab moved back onto it -- is written over; a wide
        // character half under it leaves its left cell blank.
        let mut end: u16 = cells.iter().map(|cell| cell.cells).sum();
        while end >= column {
            let Some(cell) = cells.pop() else { break };
            end -= cell.cells;
            cells.extend((end + 1..column).map(|_| WalkedCell::blank()));
            end = end.max(column - 1);
        }
        cells.push(WalkedCell {
            text: cluster.into(),
            cells: width,
            styled: true,
        });
        column = column.saturating_add(width);
    }
    rows.push(cells);
    rows.iter()
        .map(|cells| {
            let mut out = String::from(style);
            let mut blank = false;
            for cell in cells {
                if cell.styled == blank {
                    out.push_str(if blank { style } else { reset });
                    blank = !blank;
                }
                out.push_str(&cell.text);
            }
            if blank {
                out.push_str(style);
            }
            out.push_str(reset);
            out
        })
        .collect()
}

/// A line's text cut into the pieces fx's `reflowDiffRow` puts on a row each
/// (`transcript_blocks.zig:720-768@481104fd`), `room` the cells a row has
/// after the number and the sign.
///
/// * **By character, never by word**, before the first character whose cells
///   would pass the margin (`shouldWrapAt`, `display_width.zig:286-288`,
///   asked at `transcript_blocks.zig:757`): a wide one moves down whole and
///   leaves the last cell blank; one of no cells -- a mark joined to the
///   character before it -- is never moved (`:751-755`).
/// * **A tab is no cells** here, as fx counts every C0 control
///   (`displayUnitAt`, `display_width.zig:241-244`), though it is drawn
///   wider; the cells it takes are the row walker's to run on ([`walked`]),
///   as fx's are.
/// * **A character's cells are the screen's own measure** ([`wrap::width`],
///   which the frame places and clips a row by), a grapheme cluster at a
///   time, where fx counts with its `display_width` a unit at a time (an
///   emoji sequence, a character and its variation selector, else one code
///   point). They count apart for a skin-tone modifier after no emoji,
///   which fx counts as none and a terminal draws two cells wide, so fx's
///   row runs past the margin where this one breaks before it
///   (`parity-ledger.toml`'s `filler-modifier-count`). A scalar a terminal
///   draws wider than this measure and fx both count it
///   (`super::drawn_wider`) never reaches here: a file's line names it
///   ([`terminal_safe_line`]'s `drawn_wider_named`). They cut apart in a
///   cluster of two characters fx counts a
///   cell or more each, conjoining jamo (`U+1100 U+1161`), which fx may cut
///   between them where this keeps the cluster whole.
///
/// Nothing in `text` is a byte a terminal acts on ([`terminal_safe_line`]
/// spelled every one), so a spelling such as `\x1b` or `\u{202e}` is cut
/// where the margin falls like any other text, as fx's is: each piece of it
/// printable ASCII.
fn reflowed(text: &str, room: u16) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut piece = String::new();
    let mut used = 0u16;
    let mut rest = text;
    while let Some(cluster) = wrap::first_cluster(rest) {
        rest = &rest[cluster.len()..];
        let cells = if cluster == "\t" {
            0
        } else {
            wrap::cluster_width(cluster)
        };
        if cells > 0 && used.saturating_add(cells) > room {
            pieces.push(std::mem::take(&mut piece));
            used = 0;
        }
        piece.push_str(cluster);
        used = used.saturating_add(cells);
    }
    pieces.push(piece);
    pieces
}

/// A line of a change as the permission boundary spelled it
/// (`crate::permission::bounded_diff_side`), read back to the file's own text:
/// `\\` a backslash, `\t` a tab, `\r` a carriage return, `\u{…}` the code point
/// it names. The boundary spends a backslash on every name and doubles the
/// file's own, so each backslash here begins one of those; a backslash that
/// begins none of them (text that did not come from the boundary: a log
/// written by hand) is kept as it is.
///
/// What this returns is never written as it is: [`terminal_safe_line`] spells
/// every byte of it a terminal would act on.
fn unspelled(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let after = &rest[1..];
        let (character, len) = if after.starts_with('\\') {
            (Some('\\'), 2)
        } else if after.starts_with('t') {
            (Some('\t'), 2)
        } else if after.starts_with('r') {
            (Some('\r'), 2)
        } else {
            match after
                .strip_prefix("u{")
                .and_then(|digits| digits.split_once('}'))
                .filter(|(hex, _)| {
                    (1..=6).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .and_then(|(hex, _)| {
                    u32::from_str_radix(hex, 16)
                        .ok()
                        .map(|code| (code, hex.len()))
                })
                .and_then(|(code, digits)| char::from_u32(code).map(|c| (c, digits)))
            {
                Some((character, digits)) => (Some(character), 1 + 2 + digits + 1),
                None => (None, 1),
            }
        };
        match character {
            Some(character) => out.push(character),
            None => out.push('\\'),
        }
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

/// One line of a file, ready to draw, as fx v0.0.16 writes one
/// (`appendTerminalSafeLine`, `src/core/shared/text_utils.zig:419-442@481104fd`):
///
/// * a carriage return that ends the line is dropped (`:429`);
/// * a tab stays (`:432-436`);
/// * every other C0 control and `DEL` is `\xNN`, two lower-case hex digits
///   (`terminalSafeToken`, `:645-646`; `writeByteEscape`, `:675-686`);
/// * a C1 control, a zero-width or directional mark, a line or paragraph
///   separator, an embedding, an override, an isolate, an invisible operator
///   and the byte-order mark are `\u{NNNN}`, at least four lower-case hex
///   digits (`isNonPrintingCodepoint`, `:703-708`; `writeCodepointEscape`,
///   `:688-701`) -- and so is the Arabic letter mark (`U+061C`), which fx
///   writes as itself: it reorders the text around it as the marks fx names
///   do (`approval_view`'s `reorders`), so it is named here too
///   (`scripts/fxcap/parity-ledger.toml`, `ctrl-o-arabic-letter-mark`);
/// * everything else is itself (`:666`).
///
/// fx also writes `\xNN` for each byte outside a valid UTF-8 sequence
/// (`:652-662`); a line here is a `str`, so it has none -- a file that is not
/// UTF-8 is never edited (`crate::tools::mutate`), and a write's review of one
/// says so in words ([`crate::permission::non_text_summary`]).
fn terminal_safe_line(line: &str) -> String {
    use std::fmt::Write as _;
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    for character in line.chars() {
        let code = u32::from(character);
        if character == '\t' {
            out.push('\t');
        } else if code < 0x20 || code == 0x7f {
            let _ = write!(out, "\\x{code:02x}");
        } else if fx_names(code) || character == '\u{061c}' {
            let _ = write!(out, "\\u{{{code:04x}}}");
        } else {
            out.push(character);
        }
    }
    drawn_wider_named(&out).into_owned()
}

/// `text` with every character a terminal was measured drawing wider than
/// xfx -- and fx v0.0.16 -- counts it written `\u{NNNN}`, as fx writes a mark
/// it names (`writeCodepointEscape`, `text_utils.zig:688-701@481104fd`): what
/// `super::drawn_wider` lists, but `U+FE0F` after a character that takes an
/// emoji presentation and such a character with its `U+FE0F` after it, which
/// both terminals draw at the two cells xfx counts (`super::approval_view`'s
/// `agreed_presentation`, the review's rule); and one that takes no cell right
/// after a tab, which the row's walker draws nowhere, as fx's does
/// (`full_transcript_screen.zig:4017-4034@481104fd`).
///
/// fx writes them as themselves on this screen. Copied, a file's or a tool's
/// line does not read here as it holds: tmux 3.7b draws `U+261D`, `U+26F9`,
/// `U+270C`-`U+270D`, `U+1F3CB`-`U+1F3CC`, `U+1F574`-`U+1F575`, `U+1F590`
/// two cells and `U+E0002`-`U+E001F` one, libghostty-vt `U+2E3A`-`U+2E3B`
/// two, where both count one or none, and tmux a letter or a soft hyphen
/// with `U+FE0F` after it two, where both count one; so the cells after one
/// stand right of where the frame holds them, a row that ends at the margin
/// by the count runs past it, and the anchor after the next glyph with a
/// variation selector (`super::grid`'s `put_unit`, upstream's own) puts the
/// cursor back over glyphs already drawn, which the glyphs after it then
/// overwrite. `p5-ctrlo-wider-diff-fam`'s line 2,
/// `fam ☝ ⸺ 🖐 x` U+E0002 `y a` U+FE0F `b`, reads `fam ☝ ⸺ 🖐 x` U+E0002
/// `b` on tmux under fx and under the bytes xfx wrote before this, and
/// `fam ☝ ⸺ 🖐 xy b` on libghostty-vt (`.prd/tui-phase5/receipts/ctrlo-wider/`;
/// `scripts/fxcap/parity-ledger.toml`, `ctrl-o-drawn-wider-named`).
///
/// **Display only, and on every surface that writes the model's or a file's
/// text through a frame or as the document's rows:** a file's or a tool's line
/// here, an answer -- prose, a code panel, a table's cells, operational text
/// -- in the document and on this screen, and a prompt's row on this screen
/// ([`shown_event`]; `super::shell`'s `present`). What is kept is the text as
/// written: the journal, the reply `/copy` copies (`WorkHandle::replies`)
/// and the events this screen records (`FullTranscript::presented`) are untouched,
/// and only the rows drawn from them name. An escape sequence the presenter
/// wrote (a colour, an OSC 8 link) is passed over whole, so a link's target is
/// never rewritten; a character on either side of one is not taken as the
/// other's neighbour.
pub(crate) fn drawn_wider_named(text: &str) -> Cow<'_, str> {
    use std::fmt::Write as _;
    if text.is_ascii() || !text.chars().any(super::drawn_wider::drawn_wider) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    // The character before this one, when it was written as itself.
    let mut before: Option<char> = None;
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(len) = super::pacer::escape_at(rest) {
            out.push_str(&rest[..len]);
            rest = &rest[len..];
            before = None;
            continue;
        }
        let Some(character) = rest.chars().next() else {
            break;
        };
        rest = &rest[character.len_utf8()..];
        let agreed = if character == '\u{fe0f}' {
            before.is_some_and(super::approval_view::agreed_presentation)
        } else {
            rest.starts_with('\u{fe0f}') && super::approval_view::agreed_presentation(character)
        };
        let undrawn = before == Some('\t') && wrap::width(character.encode_utf8(&mut [0; 4])) == 0;
        if super::drawn_wider::drawn_wider(character) && !agreed && !undrawn {
            let _ = write!(out, "\\u{{{:04x}}}", u32::from(character));
            before = None;
        } else {
            out.push(character);
            before = Some(character);
        }
    }
    Cow::Owned(out)
}

/// `event` as a row of an answer shows it: every character a terminal draws
/// wider than it is counted named ([`drawn_wider_named`]) in its prose, its
/// code and its label and its table's cells, before any of them is laid
/// out, so the rows
/// are measured as they are drawn. Display only; the event the screen records
/// is the presenter's (`FullTranscript::presented`).
///
/// fx v0.0.16 writes an answer's text as itself, and the rows lose glyphs on
/// both measured terminals (`p5-ctrlo-wider-inline-fam`, xfx at `88c2fec1`
/// like fx: a U+261D at the margin dropped on tmux 3.7b, a U+2E3A on
/// libghostty-vt, four U+261D in front costing the row its `TAIL` on tmux,
/// and on this screen's rows the anchor after a glyph with a variation
/// selector writing over `y a`; `.prd/tui-phase5/receipts/ctrlo-wider/`,
/// `red-r2.txt`): unsafe to copy, as a file's line is
/// (`scripts/fxcap/parity-ledger.toml`, `answer-drawn-wider-named`).
pub(crate) fn shown_event(event: markdown::Event) -> markdown::Event {
    let named = |text: String| match drawn_wider_named(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(named) => named,
    };
    match event {
        markdown::Event::Text(text) => markdown::Event::Text(named(text)),
        markdown::Event::CodeBlock(mut block) => {
            block.code = named(std::mem::take(&mut block.code));
            // The fence's word, drawn into the panel's header rule
            // (`blocks::append_code_panel_header`): the model's too. A
            // language name that resolves is ASCII and stays.
            block.language = named(std::mem::take(&mut block.language));
            markdown::Event::CodeBlock(block)
        }
        markdown::Event::Table(mut table) => {
            for row in &mut table.rows {
                for cell in &mut row.cells {
                    *cell = named(std::mem::take(cell));
                }
            }
            markdown::Event::Table(table)
        }
        markdown::Event::ThematicRule => markdown::Event::ThematicRule,
    }
}

/// fx's `isNonPrintingCodepoint` (`text_utils.zig:703-708@481104fd`).
fn fx_names(code: u32) -> bool {
    (0x80..=0x9f).contains(&code)
        || (0x200b..=0x200f).contains(&code)
        || (0x2028..=0x202e).contains(&code)
        || (0x2060..=0x206f).contains(&code)
        || code == 0xfeff
}

/// Everything `transcript` has queued, laid out as the rows a terminal would
/// be left holding (`super::shell`'s `trailer_rows`): each append rewrites the
/// rows it does not scroll in, at the bottom of what is already there.
fn drained(mut transcript: Transcript, palette: Palette) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    while transcript
        .emit_front(palette, |append| {
            let settled = append.rows.len() - append.scroll.min(append.rows.len());
            rows.truncate(rows.len().saturating_sub(settled));
            rows.extend(append.rows.iter().cloned());
            Landed::<std::convert::Infallible>::All
        })
        .is_some()
    {}
    // An entry's blank rows above and below are the screen's to give it, one
    // between each two entries, as upstream's projection does.
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    let leading = rows.iter().take_while(|row| row.is_empty()).count();
    rows.drain(..leading);
    rows
}

/// The card: the rail and the text in bold, as the document has it
/// (`super::shell`'s `write_card`).
fn card(text: &str, cols: u16, palette: Palette) -> Vec<String> {
    const BOLD: &str = "\u{1b}[1m";
    const RESET: &str = "\u{1b}[0m";
    let mut transcript = Transcript::new(cols);
    transcript.queue_gutter(Gutter::Rail);
    let card = text
        .split('\n')
        .map(|line| format!("{BOLD}{line}{RESET}"))
        .collect::<Vec<_>>()
        .join("\n");
    transcript.queue_push(&card, Role::Plain);
    transcript.queue_end_line();
    transcript.queue_gutter(Gutter::None);
    drained(transcript, palette)
}

/// One whole line in `role`, as the document has it.
fn line(text: &str, role: Role, cols: u16, palette: Palette) -> Vec<String> {
    let mut transcript = Transcript::new(cols);
    super::shell::queue_line(&mut transcript, text, role);
    drained(transcript, palette)
}

fn notice_rows(notice: &Notice, cols: u16, palette: Palette) -> Vec<String> {
    let mut transcript = Transcript::new(cols);
    super::shell::queue_notice(&mut transcript, notice);
    drained(transcript, palette)
}

/// What the presenter completed, laid out as the document lays it out: prose
/// in the two-column gutter, code, tables and rules as blocks of their own
/// (`super::shell`'s `present`, `write_prose` and `write_structure`).
fn answer(events: &[markdown::Event], cols: u16, palette: Palette) -> Vec<String> {
    let mut writer = Prose {
        transcript: Transcript::new(cols),
        open: false,
        held: 0,
        cols,
        light: palette.mode == Mode::Light,
    };
    for event in events {
        writer.present(shown_event(event.clone()));
    }
    writer.close();
    drained(writer.transcript, palette)
}

/// `text` laid out as an answer that says it would be, for Markdown that is
/// shown somewhere else: a question of the model's ([`super::question`]). `text`
/// is made safe by whoever asks.
pub(crate) fn markdown_rows(text: &str, cols: u16, palette: Palette) -> Vec<String> {
    let theme = markdown::theme::builtin(palette.mode == Mode::Light);
    let mut presenter =
        markdown::MarkdownProcessor::with_styles(markdown::ansi::Styles::new(theme));
    let mut events = presenter.feed(text);
    events.extend(presenter.finish());
    answer(&events, cols, palette)
}

/// The answer's writer, on a transcript of its own.
struct Prose {
    transcript: Transcript,
    open: bool,
    held: usize,
    cols: u16,
    light: bool,
}

impl Prose {
    fn present(&mut self, event: markdown::Event) {
        match event {
            markdown::Event::Text(text) => self.prose(&text),
            markdown::Event::CodeBlock(block) => {
                let theme = markdown::theme::builtin(self.light);
                let rows = blocks::code_block_row_bytes(&block, self.cols, &theme);
                self.structure(&rows);
            }
            markdown::Event::Table(table) => {
                let rows = blocks::table_row_bytes(&table, self.cols);
                self.structure(&rows);
            }
            markdown::Event::ThematicRule => {
                let rule = blocks::render_thematic_rule(self.cols);
                self.structure(&rule);
            }
        }
    }

    fn prose(&mut self, text: &str) {
        let mut text = text;
        if !self.open {
            text = text.trim_start_matches('\n');
            if text.is_empty() {
                return;
            }
            self.finish_line();
            self.transcript.queue_gutter(Gutter::Indent);
            self.open = true;
        }
        let body = text.trim_end_matches('\n');
        if !body.is_empty() {
            if self.held > 0 {
                let breaks = "\n".repeat(self.held);
                self.held = 0;
                self.transcript.queue_push(&breaks, Role::Plain);
            }
            self.transcript.queue_push(body, Role::Plain);
        }
        self.held += text.len() - body.len();
    }

    fn close(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.held = 0;
        self.finish_line();
        self.transcript.queue_gutter(Gutter::None);
        self.transcript.queue_end_line();
    }

    fn structure(&mut self, rows: &str) {
        self.close();
        self.finish_line();
        for row in rows.trim_end_matches('\n').split('\n') {
            self.transcript.queue_push(row, Role::Plain);
            self.transcript.queue_end_line();
        }
        self.transcript.queue_end_line();
    }

    fn finish_line(&mut self) {
        if self.transcript.open_line() {
            self.transcript.queue_end_line();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tools::{read, terminal};
    use serde_json::json;

    const DARK: Palette = Palette { mode: Mode::Dark };

    /// 2026-10-06 14:43:50.620 UTC, the moment the capture's second entry is
    /// stamped with (`fx-tools-single-40x120-full`).
    const AT: i64 = 1_791_297_830_620;

    /// [`AT`] under a call's own line.
    const TIME: &str = "    14:43:50";

    fn fixed() -> i64 {
        AT
    }

    fn record() -> FullTranscript {
        FullTranscript::with_clock(fixed)
    }

    fn finished(
        ok: bool,
        reason: &str,
        outcome: Outcome,
        changes: Option<LineChanges>,
    ) -> super::super::toolgroup::Finished {
        super::super::toolgroup::Finished {
            ok,
            outcome,
            changes,
            reason: Some(reason.to_string()).filter(|reason| !reason.is_empty()),
            file: None,
        }
    }

    #[test]
    fn an_arguments_rows_are_held_at_their_count() {
        // GRID-ROW-COST, item 5: Ctrl-O keeps an argument's rows for as long
        // as its layout, and an argument of megabytes is a hundred thousand
        // rows and more -- laid line by line into a vector the growth leaves
        // larger than its rows (28 672 for 21 001 here, `red-memory.txt`).
        // The rows are the same rows.
        let lines = format!("{}\n", "x\ty ".repeat(100)).repeat(3000);
        let text: Rc<str> = Rc::from(format!("content: {lines}"));
        let wrapped = Indented::new(Rc::clone(&text), text.len(), 120);
        assert!(
            wrapped.rows.len() > 6000,
            "the repro's text is not long: {}",
            wrapped.rows.len()
        );
        assert_eq!(wrapped.rows.capacity(), wrapped.rows.len());
        assert!(!wrapped.tabs.is_empty());
        assert_eq!(wrapped.tabs.capacity(), wrapped.tabs.len());
    }

    /// Upstream's own cases (`transcript_blocks.zig:3220-3247`): a body row
    /// that opens with a tree branch stands under the notice's glyph, where
    /// every other row is two columns in, and the branch's own wrapped rows
    /// are two in again (`noticeContinuationIndent`, `:1718-1725`) -- the
    /// shape of a skill load notice (`fx-skills-40x120-sent`).
    #[test]
    fn a_notice_rows_tree_branch_stands_under_its_glyph() {
        for (body, cols, expected) in [
            (
                "2 skills loaded\n\u{251c} Loaded alpha\n\u{2514} Loaded beta",
                40,
                &[
                    "» 2 skills loaded",
                    "\u{251c} Loaded alpha",
                    "\u{2514} Loaded beta",
                ][..],
            ),
            (
                "Ready\n\u{2514} alpha beta gamma",
                12,
                &["» Ready", "\u{2514} alpha beta", "  gamma"][..],
            ),
            (
                "alpha \u{2514} beta",
                8,
                &["» alpha", "  \u{2514} beta"][..],
            ),
            (
                "Ready\nordinary prose",
                40,
                &["» Ready", "  ordinary prose"][..],
            ),
            (
                "Ready\n\n\u{2514} after a blank\nthen prose",
                40,
                &["» Ready", "", "\u{2514} after a blank", "  then prose"][..],
            ),
        ] {
            let rows = notice_rows(&Notice::neutral("", body), cols, DARK);
            assert_eq!(plain(&rows), expected, "{body:?} at {cols}");
        }
    }

    fn plain(rows: &[String]) -> Vec<String> {
        rows.iter().map(|row| unpainted(row)).collect()
    }

    fn command(text: &str) -> Shown {
        terminal::TERMINAL.shown(&json!({"action": "exec", "command": text}))
    }

    fn read(path: &str) -> Shown {
        read::READ_FILE.shown(&json!({ "path": path }))
    }

    /// The whole screen with no colour, at 40x120.
    fn screen(record: &FullTranscript) -> Vec<String> {
        plain(&record.rows(120, 40, DARK, None))
    }

    #[test]
    fn each_entry_says_when_it_happened_with_one_blank_row_between_entries() {
        // `fx-fulltranscript-40x120-full`: the day a prompt was sent is under
        // it, a call's line right under the text it wrote, and the turn's
        // totals after the moment they were counted.
        let mut record = record();
        record.welcome();
        record.prompt("run the loop");
        record.answer("Now a missing file.\n");
        record.called(call(answered(None)));
        record.usage("  5s (\u{2191}3 \u{2193}200)");
        let rows = screen(&record);
        assert!(rows[0].starts_with("x\u{1d487}x v"), "{rows:?}");
        assert_eq!(
            &rows[1..11],
            [
                "",
                "\u{2503} run the loop",
                "  Oct 6 14:43:50",
                "",
                "  Now a missing file.",
                "  14:43:50 \u{b7} model-a \u{b7} 0.3 s \u{b7} in 1,200 \u{b7} out 40",
                "",
                "  Turn \u{b7} 14:43:50 \u{b7} 5s (\u{2191}3 \u{2193}200)",
                "",
                "",
            ]
        );
    }

    /// A request to `model-a` that settled at [`AT`].
    fn call(end: CallEnd) -> ModelCall {
        let counted = matches!(end, CallEnd::Answered { .. });
        ModelCall {
            at_ms: AT,
            elapsed_ms: 300,
            provider: "gateway".to_string(),
            model: "fake/model-a".to_string(),
            input_tokens: counted.then_some(1_200),
            output_tokens: counted.then_some(40),
            end,
            ..ModelCall::default()
        }
    }

    fn answered(on_try: Option<u32>) -> CallEnd {
        CallEnd::Answered {
            finish: "stop".to_string(),
            on_try,
        }
    }

    fn failed(resent: Option<u32>) -> CallEnd {
        CallEnd::Failed {
            failure: "server_error".to_string(),
            detail: Some("HTTP 500 \u{b7} upstream exploded".to_string()),
            retry_after_s: None,
            resent: resent.map(|on_try| crate::session::Resent {
                on_try,
                cause: "Gateway error".to_string(),
            }),
        }
    }

    #[test]
    fn a_failed_call_is_two_lines_apart_from_the_text_and_an_error_only_when_nothing_went_again() {
        // `fx-interrupt-recovery-40x120-full`, and a last failure.
        let mut record = record();
        record.prompt("try it");
        record.called(call(failed(Some(2))));
        record.answer("Recovered answer.\n");
        record.called(call(answered(Some(2))));
        record.called(call(failed(None)));
        assert_eq!(
            &screen(&record)[3..12],
            [
                "  14:43:50 \u{b7} Gateway error \u{b7} retrying (try 2)",
                "    gateway \u{b7} model-a \u{b7} server error",
                "",
                "  Recovered answer.",
                "  14:43:50 \u{b7} model-a \u{b7} 0.3 s \u{b7} in 1,200 \u{b7} out 40 \u{b7} recovered on try 2",
                "",
                "  Error \u{b7} 14:43:50 \u{b7} server error",
                "    gateway \u{b7} model-a",
                "",
            ]
        );
        // Grey, every row.
        let painted = record.rows(120, 40, DARK, None);
        assert_eq!(
            painted[9],
            "\u{1b}[38;5;245m  Error \u{b7} 14:43:50 \u{b7} server error\u{1b}[0m"
        );
    }

    #[test]
    fn a_calls_line_goes_above_the_tools_its_reply_was_writing_and_above_a_stops_line() {
        // `appendFullOnlyNoticeAtomic` (`store.zig@v0.0.21`): what the reply
        // wrote begins after it, so its line is above them, and a stopped
        // call's above the line that says the turn was.
        let mut record = record();
        record.tool_written("a", &read("a.txt"));
        record.tool_written("b", &read("b.txt"));
        assert_eq!(
            &screen(&record)[..4],
            [
                "\u{25cf} Preparing to read a.txt",
                TIME,
                "",
                "\u{25cf} Preparing to read b.txt"
            ]
        );
        record.called(call(answered(None)));
        record.tool_started("a", &read("a.txt"));
        let rows = screen(&record);
        assert!(rows[0].contains("model-a"), "{rows:#?}");
        assert_eq!(rows[2], "\u{25cf} Reading a.txt");
        assert_eq!(rows[5], "\u{25cf} Preparing to read b.txt");
        // The rest of a reply that is not used never was.
        record.tools_unwritten();
        assert!(!screen(&record).iter().any(|row| row.contains("b.txt")));
        // What came for a call finds it wherever it now is.
        record.observe(&UiEvent::ToolDetail {
            call_id: "a".into(),
            detail: Detail::Result("one".into()),
        });
        assert_eq!(screen(&record)[4], "    one");

        let mut record = self::record();
        record.answer("half\n");
        record.block(
            &[("\u{25aa} Cancelled".to_string(), DocumentRow::Plain)],
            Mode::Dark,
        );
        record.called(call(CallEnd::Stopped));
        assert_eq!(
            &screen(&record)[..4],
            [
                "  half",
                "  14:43:50 \u{b7} model-a \u{b7} 0.3 s \u{b7} cancelled",
                "",
                "\u{25aa} Cancelled"
            ]
        );
    }

    #[test]
    fn half_an_answer_is_taken_back_when_the_whole_one_takes_its_place() {
        let mut record = record();
        record.prompt("ask");
        record.answer("The half, with code.\n\n```sh\nx\n```\n");
        record.called(call(failed(Some(2))));
        record.take_back();
        record.answer("The whole.\n");
        record.called(call(answered(Some(2))));
        let rows = screen(&record);
        assert!(!rows.iter().any(|row| row.contains("half")), "{rows:#?}");
        assert!(rows[3].contains("retrying (try 2)"), "{rows:#?}");
        assert_eq!(rows[6], "  The whole.");
        assert!(rows[7].contains("recovered on try 2"), "{rows:#?}");
        // One that another request wrote stays, whatever is taken back.
        record.answer("Half of the next.\n");
        record.take_back();
        assert_eq!(screen(&record)[6], "  The whole.");
        // And nothing is where something else was written since.
        record.notice(&Notice::neutral("note", "between"));
        record.take_back();
        assert_eq!(screen(&record)[6], "  The whole.");
    }

    #[test]
    fn a_line_names_its_day_only_when_the_entry_above_it_was_of_another() {
        // A session gone on with the next day (`formatLineTime`).
        const DAY: i64 = 86_400_000;
        let mut record = record();
        record.stamp_with(Some(AT));
        record.usage("1s");
        record.stamp_with(Some(AT + DAY));
        record.notice(&Notice::neutral("status", "on"));
        record.notice(&Notice::neutral("status", "off"));
        record.stamp_with(Some(AT + 2 * DAY));
        record.tool_started("a", &read("a.txt"));
        let rows = screen(&record);
        assert_eq!(rows[0], "  Turn \u{b7} 14:43:50 \u{b7} 1s");
        assert_eq!(rows[2], "  Oct 7 14:43:50 \u{b7} status: on");
        assert_eq!(rows[4], "  14:43:50 \u{b7} status: off");
        assert_eq!(rows[7], "    Oct 8 14:43:50");
        // What is above decides it, so a line laid out already is again when
        // that changes.
        record.stamp_with(Some(AT + DAY));
        record.insert(1, Body::Notice(Notice::neutral("late", "")));
        assert_eq!(
            screen(&record)[4],
            "  14:43:50 \u{b7} status: on",
            "{:#?}",
            screen(&record)
        );
    }

    #[test]
    fn the_keys_are_the_last_row_under_a_blank_one() {
        // `fx-fulltranscript-40x120-full` rows 39 and 40, and their SGR.
        let rows = record().rows(120, 40, DARK, None);
        assert_eq!(rows.len(), 40);
        assert_eq!(rows[38], "");
        assert_eq!(
            rows[39],
            "  \u{1b}[38;5;245mesc close \u{b7} pgup/pgdn scroll\u{1b}[0m"
        );
        assert_eq!(record().caret(40), (40, 0));
        // A setting's note stands at its right end.
        let note = StatusNote::of(&Notice::neutral("fast", "on"));
        let rows = plain(&record().rows(120, 40, DARK, Some(&note)));
        assert!(rows[39].starts_with("  esc close"), "{:?}", rows[39]);
        assert!(rows[39].ends_with(" fast: on"), "{:?}", rows[39]);
        assert_eq!(wrap::width(&rows[39]), 120);
    }

    #[test]
    fn a_short_screen_gives_up_the_blank_row_and_then_the_keys_before_the_record() {
        for (height, shows, keys) in [(5u16, 3, true), (3, 1, true), (2, 1, true), (1, 1, false)] {
            assert_eq!(viewport(height), shows, "{height} rows");
            let mut record = record();
            record.prompt("a prompt long enough to wrap on a narrow screen of twenty cells");
            let rows = record.rows(20, height, DARK, None);
            assert_eq!(rows.len(), usize::from(height));
            for row in &rows {
                assert!(wrap::width(row) <= 20, "{row:?}");
            }
            let last = plain(&rows).pop().expect("a row");
            assert_eq!(last.contains("esc close"), keys, "{height} rows: {last:?}");
            let (caret, _) = record.caret(height);
            assert!((1..=height).contains(&caret));
        }
    }

    #[test]
    fn what_is_under_a_call_is_dim_four_columns_in() {
        // `fx-fulltranscript-40x120-full.ansi`.
        let mut record = record();
        record.tool_started("c1", &command("echo boom; echo err >&2; exit 3"));
        record.observe(&UiEvent::ToolDetail {
            call_id: "c1".into(),
            detail: Detail::Command {
                output: "boom\nerr".into(),
                status: Some("exit code 3".into()),
            },
        });
        record.tool_finished("c1", &finished(true, "", Outcome::Exited(3), None));
        let rows = record.rows(120, 40, DARK, None);
        assert_eq!(
            &rows[1..6],
            [
                "\u{1b}[38;5;245m    14:43:50\u{1b}[0m",
                "\u{1b}[38;5;245m    boom\u{1b}[0m",
                "\u{1b}[38;5;245m    err\u{1b}[0m",
                "\u{1b}[38;5;245m    exit code 3\u{1b}[0m",
                "",
            ]
        );
    }

    #[test]
    fn a_calls_row_is_the_groups_in_the_default_foreground_with_its_command_words_coloured() {
        // `fx-fulltranscript-40x120-full.ansi` row 13 against `-end.ansi` row
        // 9: the inline row is the statusline grey throughout, the full
        // screen's is the default foreground with the shell's words in 252.
        let mut record = record();
        record.tool_started("c", &command("echo boom; exit 3"));
        record.tool_finished("c", &finished(true, "", Outcome::Exited(3), None));
        let rows = record.rows(120, 40, DARK, None);
        assert_eq!(
            rows[0],
            "\u{1b}[38;5;252m\u{25cf}\u{1b}[0m Exited 3 \u{1b}[38;5;252mecho\u{1b}[39m boom\u{1b}[38;5;252m;\u{1b}[39m \u{1b}[38;5;252mexit\u{1b}[39m 3"
        );
        // One that is not over yet has no colour for its mark
        // (`fx-p5-transcript-tools-40x120-full-running`).
        let mut record = self::record();
        record.tool_written("w", &read("a.txt"));
        record.tool_started("r", &read("b.txt"));
        for (at, line) in [(0, "Preparing to read a.txt"), (3, "Reading b.txt")] {
            assert_eq!(
                record.rows(120, 40, DARK, None)[at],
                format!("\u{25cf}\u{1b}[0m {line}")
            );
        }
        // One that did what it was asked has a dimmer mark
        // (`fx-resume-tools-40x120-live-ctrl-o-up1`).
        let mut record = self::record();
        record.tool_started("r", &read("a.txt"));
        record.tool_finished("r", &finished(true, "", Outcome::Finished, None));
        assert_eq!(
            record.rows(120, 40, DARK, None)[0],
            "\u{1b}[38;5;250m\u{25cf}\u{1b}[0m Read a.txt"
        );
    }

    #[test]
    fn each_call_of_a_group_is_a_line_of_its_own_with_what_it_returned_under_it() {
        // `fx-resume-tools-40x120-live-ctrl-o`: no header over the group and
        // no tree beside its calls (v0.0.21).
        let mut record = record();
        record.tool_started("c2", &read("missing.txt"));
        record.tool_finished(
            "c2",
            &finished(
                false,
                "Path not found: missing.txt",
                Outcome::Finished,
                None,
            ),
        );
        record.observe(&UiEvent::ToolDetail {
            call_id: "c2".into(),
            detail: Detail::Result("Path not found: missing.txt".into()),
        });
        record.tool_started("c3", &command("echo boom; echo err >&2; exit 3"));
        record.observe(&UiEvent::ToolDetail {
            call_id: "c3".into(),
            detail: Detail::Command {
                output: "boom\nerr".into(),
                status: Some("exit code 3".into()),
            },
        });
        record.tool_finished("c3", &finished(true, "", Outcome::Exited(3), None));
        record.tool_started("c4", &read("a.txt"));
        record.observe(&UiEvent::ToolDetail {
            call_id: "c4".into(),
            detail: result(
                "read_file",
                "<path>a.txt</path>\n<content>\n1\talpha line 1\n2\talpha line 2\n</content>",
            ),
        });
        record.tool_finished("c4", &finished(true, "", Outcome::Finished, None));
        let rows = screen(&record);
        assert_eq!(
            &rows[..16],
            [
                "\u{25cf} Couldn't read missing.txt: Path not found: missing.txt",
                TIME,
                "    Path not found: missing.txt",
                "",
                "\u{25cf} Exited 3 echo boom; echo err >&2; exit 3",
                TIME,
                "    boom",
                "    err",
                "    exit code 3",
                "",
                "\u{25cf} Read a.txt",
                TIME,
                "    1    alpha line 1",
                "    2    alpha line 2",
                "",
                "",
            ]
        );
    }

    #[test]
    fn arguments_the_row_already_shows_are_left_out_and_the_rest_listed_in_schema_order() {
        // `fx-approvals-cc-40x120-full`: a denied edit lists what it was asked
        // to do, but the file, which its own line names.
        let input = json!({
            "new_string": "ALPHA LINE TWO",
            "old_string": "alpha line 2",
            "path": "a.txt"
        });
        let mut record = record();
        record.observe(&UiEvent::ToolDetail {
            call_id: "e1".into(),
            detail: Detail::Arguments(arguments("edit_file", &input)),
        });
        record.tool_started("e1", &crate::tools::mutate::EDIT_FILE.shown(&input));
        record.tool_finished("e1", &finished(false, "declined", Outcome::Denied, None));
        let rows = screen(&record);
        assert_eq!(
            &rows[..4],
            [
                "\u{2298} Denied a.txt",
                "    old_string: alpha line 2",
                "    new_string: ALPHA LINE TWO",
                TIME,
            ]
        );

        // A command's row names the command, and `exec` is the only action
        // `terminal` has: neither is listed again, and nothing else is left.
        let mut record = self::record();
        let input = json!({"action": "exec", "command": "ls"});
        record.observe(&UiEvent::ToolDetail {
            call_id: "t".into(),
            detail: Detail::Arguments(arguments("terminal", &input)),
        });
        record.tool_started("t", &command("ls"));
        record.tool_finished("t", &finished(true, "", Outcome::Exited(0), None));
        let rows = screen(&record);
        assert_eq!(&rows[..3], ["\u{25cf} Ran ls", TIME, ""]);

        // Upstream's own rule, and only it: every argument but the captured
        // command's `exec` and a value the row already shows
        // (`full_transcript_screen.zig:6498-6511`; `exec` is the captured
        // `terminal` action, `captured_command.zig:26`). Its `shell` lists
        // `action: run` and `yield_time_ms` by the same rule
        // (`fx-resume-tools-40x120-live-ctrl-o`); `terminal`'s one other
        // field is `cwd`, listed when given.
        let mut record = self::record();
        let input = json!({"action": "exec", "command": "ls", "cwd": "sub"});
        record.observe(&UiEvent::ToolDetail {
            call_id: "t".into(),
            detail: Detail::Arguments(arguments("terminal", &input)),
        });
        record.tool_started("t", &command("ls"));
        record.tool_finished("t", &finished(true, "", Outcome::Exited(0), None));
        let rows = screen(&record);
        assert_eq!(&rows[..3], ["\u{25cf} Ran ls", "    cwd: sub", TIME]);
    }

    #[test]
    fn a_result_wraps_at_the_screens_edge_by_character_as_upstreams_stored_result_does() {
        // `fx-read-failures-40x120-ctrl-o`: the envelope's rows are 120 cells,
        // broken mid-word: a stored result is written through
        // the row walker, which breaks at the screen's last column and
        // repeats the indent (`appendWithSoftWrapPrefix`,
        // `full_transcript_screen.zig:3811-3870`), not word by word as an
        // argument is.
        let mut record = record();
        let input = json!({"path": "src"});
        record.tool_started("r", &read("src"));
        record.observe(&UiEvent::ToolDetail {
            call_id: "r".into(),
            detail: Detail::Arguments(arguments("read_file", &input)),
        });
        let text = format!("{} {}", "a".repeat(100), "b".repeat(30));
        record.observe(&UiEvent::ToolDetail {
            call_id: "r".into(),
            detail: result("read_file", &text),
        });
        record.tool_finished("r", &finished(false, "", Outcome::Finished, None));
        let rows = screen(&record);
        let at = rows
            .iter()
            .position(|row| row.ends_with("Couldn't read src"))
            .expect("the row");
        assert_eq!(
            &rows[at + 2..at + 4],
            [
                format!("    {} {}", "a".repeat(100), "b".repeat(15)),
                format!("    {}", "b".repeat(15)),
            ]
        );
    }

    #[test]
    fn a_trailing_line_break_is_no_row_an_argument_drops_it_and_a_result_leaves_a_blank() {
        // `fx-resume-tools-40x120-ctrl-o` / `-live-ctrl-o-up1` (D1 receipts):
        // a refused write's `content: new file\nsecond line\n` ends on its
        // second line, and a glob's `…\n - src/main.rs\n` on a blank row
        // before the next entry's gap. An argument is written without
        // its one trailing break (`appendTerminalSafeToolOutputInterruptible`,
        // `full_transcript_screen.zig:6381-6383`); a result's ends its last
        // row, and the line the detail closes with after it is that blank
        // (`appendDetailContent`, `:6618-6642`).
        let input = json!({"path": "c.txt", "content": "new file\n\nsecond line\n"});
        let mut record = record();
        record.observe(&UiEvent::ToolDetail {
            call_id: "w".into(),
            detail: Detail::Arguments(arguments("write_file", &input)),
        });
        record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
        record.tool_finished("w", &finished(false, "declined", Outcome::Denied, None));
        let pattern = json!({"pattern": "**/*.rs"});
        record.observe(&UiEvent::ToolDetail {
            call_id: "g".into(),
            detail: Detail::Arguments(arguments("glob_files", &pattern)),
        });
        record.tool_started("g", &read::GLOB_FILES.shown(&pattern));
        record.observe(&UiEvent::ToolDetail {
            call_id: "g".into(),
            detail: result(
                "glob_files",
                "[glob] 1 matches for **/*.rs\n\n - src/main.rs\n",
            ),
        });
        record.tool_finished("g", &finished(true, "", Outcome::Finished, None));
        let rows = screen(&record);
        let denied = rows
            .iter()
            .position(|row| row.ends_with("Denied c.txt"))
            .expect("the refused write");
        assert_eq!(
            &rows[denied..denied + 6],
            [
                "\u{2298} Denied c.txt",
                "    content: new file",
                "    ",
                "    second line",
                TIME,
                "",
            ]
        );
        let matched = rows
            .iter()
            .position(|row| row.ends_with("Matched **/*.rs"))
            .expect("the glob");
        assert_eq!(
            &rows[matched..matched + 7],
            [
                "\u{25cf} Matched **/*.rs",
                TIME,
                "    [glob] 1 matches for **/*.rs",
                "    ",
                "     - src/main.rs",
                "",
                "",
            ]
        );
    }

    #[test]
    fn a_change_is_shown_as_upstreams_diff_block_instead_of_its_arguments_with_no_review() {
        // `fx-approvals-cc-40x120-full` rows 19-21: the row, a blank row, and
        // `  │ 1 + new file` in the diff grey -- here for a change no approval
        // reviewed, since the change arrives from the tool that made it.
        let input = json!({"path": "c.txt", "content": "new file\n"});
        let mut record = record();
        record.observe(&UiEvent::ToolDetail {
            call_id: "w".into(),
            detail: Detail::Arguments(arguments("write_file", &input)),
        });
        record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
        record.tool_finished(
            "w",
            &finished(
                true,
                "",
                Outcome::Finished,
                Some(LineChanges {
                    added: 1,
                    removed: 0,
                }),
            ),
        );
        record.observe(&UiEvent::ToolDetail {
            call_id: "w".into(),
            detail: Detail::Result("Wrote c.txt".into()),
        });
        let before = plain(&record.rows(120, 40, DARK, None));
        assert!(
            before.iter().any(|row| row.contains("content: new file")),
            "until the change arrives the arguments say what was asked: {before:?}"
        );
        record.observe(&UiEvent::ToolDetail {
            call_id: "w".into(),
            detail: Detail::Change(ApprovalDiff::of("", "new file\n")),
        });
        let rows = record.rows(120, 40, DARK, None);
        let plain = plain(&rows);
        assert_eq!(
            &plain[..4],
            [
                "\u{25cf} Wrote c.txt +1",
                TIME,
                "",
                "  \u{2502} 1 + new file"
            ]
        );
        assert_eq!(rows[3], "\u{1b}[38;5;252m  \u{2502} 1 + new file\u{1b}[0m");
        assert!(
            !plain.iter().any(|row| row.contains("content:")),
            "the arguments were listed beside the diff that covers them: {plain:?}"
        );
    }

    #[test]
    fn a_changes_rows_write_a_files_bytes_as_fx_does_and_hand_the_terminal_none() {
        // fx v0.0.16's 9db199e4: a diff row's text goes through
        // `appendTerminalSafeLine` (`text_utils.zig:419-442@481104fd`, from
        // `diff.zig:1273`). The permission boundary spelled the sides its own
        // way (`bounded_diff_side`); the row is fx's.
        let diff = ApprovalDiff::of(
            "a\n",
            "bidi \u{202e} x\nzero\u{200b}width \u{feff} bom\nesc \u{1b}[2J c1 \u{9b}\ntab\there\ncrlf\r\nlit \\x1b\n",
        );
        let rows = diff_rows(&diff, 120, DARK);
        // Written out rather than read from `fx_names`, so a change there
        // cannot pass itself.
        let acted_on = |c: char| {
            c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{61c}')
        };
        // Only the palette's own colours are taken out, so a raw ESC -- and
        // the sequence it begins -- is still there to be seen (`plain` would
        // strip it with every other sequence).
        for row in &rows {
            let bare = [DARK.dim(), DARK.diff(), DARK.reset()]
                .iter()
                .fold(row.clone(), |row, sgr| row.replace(sgr, ""));
            assert!(
                !bare.chars().any(acted_on),
                "a row hands the terminal a character it acts on: {bare:?}"
            );
        }
        assert_eq!(
            rows,
            [
                "\u{1b}[38;5;252m  \u{2502} 1 - a\u{1b}[0m",
                "\u{1b}[38;5;252m  \u{2502} 1 + bidi \\u{202e} x\u{1b}[0m",
                "\u{1b}[38;5;252m  \u{2502} 2 + zero\\u{200b}width \\u{feff} bom\u{1b}[0m",
                "\u{1b}[38;5;252m  \u{2502} 3 + esc \\x1b[2J c1 \\u{009b}\u{1b}[0m",
                // The tab's cells, unstyled, up to column 16, as a terminal
                // leaves the cells fx's tab moves over.
                "\u{1b}[38;5;252m  \u{2502} 4 + tab\u{1b}[0m     \u{1b}[38;5;252mhere\u{1b}[0m",
                "\u{1b}[38;5;252m  \u{2502} 5 + crlf\u{1b}[0m",
                "\u{1b}[38;5;252m  \u{2502} 6 + lit \\x1b\u{1b}[0m",
            ]
        );
        // The review keeps xfx's own spelling: it is the screen a change is
        // decided on (parity-ledger.toml `review-diff-spelling`).
        let reviewed: Vec<String> = Review::of_diff(&diff)
            .rows(120, &super::super::approval_view::Styles::PLAIN)
            .into_iter()
            .map(|(row, _)| row.trim_start().to_string())
            .collect();
        assert_eq!(reviewed[1], "1 + bidi \\u{202E} x");
        assert_eq!(reviewed[5], "5 + crlf\\r");
        assert_eq!(reviewed[6], "6 + lit \\\\x1b");
    }

    /// One added line's rows at `cols`.
    fn added(line: &str, cols: u16) -> Vec<String> {
        diff_rows(&ApprovalDiff::of("", &format!("{line}\n")), cols, DARK)
    }

    /// `row` in the diff grey with the reset after it, as [`diff_rows`]
    /// writes a changed line with nothing in it to draw unstyled.
    fn diff_grey(row: &str) -> String {
        format!("{}{row}{}", DARK.diff(), DARK.reset())
    }

    #[test]
    fn a_changes_line_wider_than_the_screen_goes_on_under_its_gutter_as_fx_reflows_it() {
        // fx's `reflowDiffRow` (`transcript_blocks.zig:720-768@481104fd`,
        // from `reflowDiffBlock`, `:772-797`, for the Ctrl-O screen's diff at
        // `full_transcript_screen.zig:5917@481104fd`): the rest of a line too
        // long for the screen goes on to a row of its own, `  │ ` in the
        // row's colour and blanks under the number and the sign, the text in
        // the same column -- `  │     5678` in `p5-transcript-diffwide`'s
        // `full`. 108 `w`s and `TAIL` are the 112 cells the first row has.
        let w108 = "w".repeat(108);
        assert_eq!(
            added(&format!("{w108}TAIL5678"), 120),
            [
                diff_grey(&format!("  \u{2502} 1 + {w108}TAIL")),
                diff_grey("  \u{2502}     5678"),
            ]
        );
        // A line that reaches the last column is one row, as it was.
        assert_eq!(
            added(&format!("{w108}TAIL"), 120),
            [diff_grey(&format!("  \u{2502} 1 + {w108}TAIL"))]
        );
        // One cell more is one cell on the next row.
        assert_eq!(
            added(&format!("{w108}TAILZ"), 120),
            [
                diff_grey(&format!("  \u{2502} 1 + {w108}TAIL")),
                diff_grey("  \u{2502}     Z"),
            ]
        );
        // A line past two rows goes on to a third; a context line keeps the
        // dim grey on each, and a wider number column widens the blanks.
        let long = "x".repeat(250);
        let before: String = (1..=9).map(|n| format!("{n}\n")).collect();
        let rows = diff_rows(
            &ApprovalDiff::of(
                &format!("{before}{long}\nold\n"),
                &format!("{before}{long}\nnew\n"),
            ),
            120,
            DARK,
        );
        let context: Vec<&String> = rows.iter().filter(|row| row.contains("xx")).collect();
        let dim = |row: String| format!("{}{row}{}", DARK.dim(), DARK.reset());
        assert_eq!(
            context,
            [
                &dim(format!("  \u{2502} 10   {}", "x".repeat(111))),
                &dim(format!("  \u{2502}      {}", "x".repeat(111))),
                &dim(format!("  \u{2502}      {}", "x".repeat(28))),
            ],
            "{rows:?}"
        );
    }

    #[test]
    fn a_wide_character_at_the_margin_moves_down_whole_and_leaves_the_last_cell_blank() {
        // `shouldWrapAt` (`display_width.zig:286-288@481104fd`): a character
        // whose cells would pass the last column starts the next row, as
        // `reflowDiffRow` asks before each one (`transcript_blocks.zig:757`).
        let a111 = "a".repeat(111);
        for wide in ["\u{6f22}", "\u{1f600}"] {
            assert_eq!(
                added(&format!("{a111}{wide}TAIL"), 120),
                [
                    diff_grey(&format!("  \u{2502} 1 + {a111}")),
                    diff_grey(&format!("  \u{2502}     {wide}TAIL")),
                ],
                "{wide:?}"
            );
        }
        // A mark joined to the character in the last column stays with it:
        // what takes no cells never starts a row (`:751-755`).
        let f112 = "f".repeat(112);
        assert_eq!(
            added(&format!("{f112}\u{301}Z"), 120),
            [
                diff_grey(&format!("  \u{2502} 1 + {f112}\u{301}")),
                diff_grey("  \u{2502}     Z"),
            ]
        );
    }

    #[test]
    fn a_spelled_escape_at_the_margin_is_cut_like_any_text_and_no_row_carries_a_control() {
        // The text is fx's spelling already (`appendTerminalSafeLine`), so
        // `\x1b` and `\u{202e}` are printable ASCII and are cut where the
        // margin falls, as fx's reflow cuts them; no row, the first or a
        // continuation, holds a byte a terminal acts on.
        let acted_on = |c: char| {
            c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{61c}')
        };
        let b110 = "b".repeat(110);
        let c108 = "c".repeat(108);
        let cases = [
            (
                format!("{b110}\u{1b}[2JEND"),
                [
                    format!("  \u{2502} 1 + {b110}\\x"),
                    "  \u{2502}     1b[2JEND".to_string(),
                ],
            ),
            (
                format!("{c108}\u{202e}END"),
                [
                    format!("  \u{2502} 1 + {c108}\\u{{2"),
                    "  \u{2502}     02e}END".to_string(),
                ],
            ),
        ];
        for (line, expected) in cases {
            let rows = added(&line, 120);
            assert_eq!(rows, expected.map(|row| diff_grey(&row)), "{line:?}");
            for row in &rows {
                let bare = [DARK.dim(), DARK.diff(), DARK.reset()]
                    .iter()
                    .fold(row.clone(), |row, sgr| row.replace(sgr, ""));
                assert!(
                    !bare.chars().any(acted_on),
                    "a row hands the terminal a character it acts on: {bare:?}"
                );
            }
        }
    }

    #[test]
    fn a_tab_is_no_cells_to_the_reflow_and_the_row_walker_runs_its_overflow_on() {
        // fx counts a tab as no cells where it breaks the line
        // (`displayUnitAt`, `display_width.zig:241-244@481104fd`: a C0
        // control is none), then its row walker moves the tab to the next
        // stop of eight, at most to the last column (`nextTabStopColumn`,
        // `:292-300`; `appendWithSoftWrapPrefix`,
        // `full_transcript_screen.zig:4004-4010@481104fd`), and runs what
        // still passes the margin on to the next row with no gutter
        // (`:4019-4031`; a static row's prefix is empty, `:3848`).
        //
        // `tab` and 109 `d`s are the first row's 112 cells to the reflow;
        // drawn, the tab takes five cells, 104 `d`s fit and five run on;
        // the reflow's own row holds the last 11 under the gutter.
        let rows = added(&format!("tab\t{}", "d".repeat(120)), 120);
        assert_eq!(
            plain(&rows),
            [
                format!("  \u{2502} 1 + tab     {}", "d".repeat(104)),
                "d".repeat(5),
                format!("  \u{2502}     {}", "d".repeat(11)),
            ],
            "{rows:?}"
        );
        // The tab's cells unstyled, the rest in the diff grey -- the row
        // the walker ran on too.
        let tab = format!(
            "{}  \u{2502} 1 + tab{}     {}d",
            DARK.diff(),
            DARK.reset(),
            DARK.diff()
        );
        assert!(rows[0].starts_with(&tab), "{rows:?}");
        assert!(
            rows[1].starts_with(&format!("{}d", DARK.diff())),
            "{rows:?}"
        );
        assert!(rows.iter().all(|row| wrap::width(row) <= 120), "{rows:?}");
        // A tab one cell short of the last column moves to it, not past it:
        // `X` is in the last column and only `Y` runs on.
        let e110 = "e".repeat(110);
        assert_eq!(
            plain(&added(&format!("{e110}\tXY"), 120)),
            [format!("  \u{2502} 1 + {e110} X"), "Y".to_string()]
        );
    }

    #[test]
    fn a_row_with_no_number_or_no_room_runs_on_as_the_row_walker_lets_it() {
        // fx reflows only a row with a line number (`diffPrefix`,
        // `transcript_blocks.zig:659-695@481104fd`), and only when its
        // prefix leaves the screen a column (`:783`); the walker runs any
        // other row on to the next, mid-word and with no gutter, as it does
        // every static row (`full_transcript_screen.zig:4019-4031@481104fd`).
        let notice = diff_rows(&ApprovalDiff::of("same\n", "same\n"), 30, DARK);
        assert_eq!(
            plain(&notice),
            [
                "  \u{2502}     (the text of this file",
                " would not change)",
            ]
        );
        assert_eq!(plain(&added("abc", 6)), ["  \u{2502} 1 ", "+ abc"]);
    }

    #[test]
    fn what_takes_no_cells_stays_on_its_row_even_past_a_character_wider_than_the_room() {
        // `reflowDiffRow` writes a unit of no cells before it asks whether to
        // break (`transcript_blocks.zig:751-755@481104fd`), so it never moves
        // down -- even after a character wider than the whole room, which
        // fx breaks before at once and leaves on its row past the margin
        // (`:756-766`): an empty first row, `漢` and the tab, then `Z`.
        assert_eq!(reflowed("\u{6f22}\tZ", 1), ["", "\u{6f22}\t", "Z"]);
        assert_eq!(reflowed("ab\u{301}c", 2), ["ab\u{301}", "c"]);
    }

    #[test]
    fn a_tab_the_walker_meets_on_a_row_it_ran_on_goes_to_that_rows_next_stop() {
        // fx's walker runs a row on first, its column back to 1
        // (`full_transcript_screen.zig:4019-4022@481104fd`), and places a
        // tab after that from the column of the row it is on (`:4004-4006`,
        // `nextTabStopColumn`, `display_width.zig:292-300@481104fd`) --
        // `p5-transcript-diffwrap2` `full`, its lines 1 and 2. Both lines
        // are one piece to the reflow (a tab is no cells there): drawn, the
        // first tab takes eight cells and 104 characters fill the row.
        let blanks = " ".repeat(8);
        assert_eq!(
            plain(&added(&format!("\t{}\tZ", "b".repeat(108)), 120)),
            [
                format!("  \u{2502} 1 + {blanks}{}", "b".repeat(104)),
                "bbbb    Z".to_string(),
            ]
        );
        assert_eq!(
            plain(&added(&format!("\t{}\tXY", "a".repeat(110)), 120)),
            [
                format!("  \u{2502} 1 + {blanks}{}", "a".repeat(104)),
                "aaaaaa  XY".to_string(),
            ]
        );
        // The run-on row's tab cells unstyled, as the first row's are.
        let rows = added(&format!("\t{}\tZ", "b".repeat(108)), 120);
        assert_eq!(
            rows[1],
            format!(
                "{}bbbb{}    {}Z{}",
                DARK.diff(),
                DARK.reset(),
                DARK.diff(),
                DARK.reset()
            )
        );
        // A screen narrower than the prefix: no reflow, and the walker runs
        // the prefix itself on; the tab goes from the second row's column 3
        // to its last, 6.
        assert_eq!(plain(&added("\tab", 6)), ["  \u{2502} 1 ", "+    a", "b"]);
    }

    #[test]
    fn a_tab_after_a_row_the_walker_filled_puts_the_next_character_over_its_last_cell() {
        // A tab whose row is already full moves the walker's column back to
        // the last one (`nextTabStopColumn` gives `cols` for a column at or
        // past it, `display_width.zig:295@481104fd`), and the next
        // character, which fits there, is written over the row's last cell
        // (`shouldWrapAt(cols, 1, cols)` is false) -- `p5-transcript-
        // diffwrap2` `full` line 3: `…cZ`, then `W`. Over the right half of
        // a wide character, the character's left cell is left blank and
        // unstyled (line 13: `…i Z`); a wide character after such a tab
        // does not fit there and starts the next row, the row's last cell
        // kept (line 14).
        let blanks = " ".repeat(8);
        assert_eq!(
            plain(&added(&format!("\t{}\tZW", "c".repeat(104)), 120)),
            [
                format!("  \u{2502} 1 + {blanks}{}Z", "c".repeat(103)),
                "W".to_string(),
            ]
        );
        let rows = added(&format!("\t{}\u{6f22}\tZW", "i".repeat(102)), 120);
        assert_eq!(
            plain(&rows),
            [
                format!("  \u{2502} 1 + {blanks}{} Z", "i".repeat(102)),
                "W".to_string(),
            ]
        );
        assert!(
            rows[0].ends_with(&format!(
                "i{} {}Z{}",
                DARK.reset(),
                DARK.diff(),
                DARK.reset()
            )),
            "{rows:?}"
        );
        assert_eq!(
            plain(&added(&format!("\t{}\t\u{6f22}W", "j".repeat(104)), 120)),
            [
                format!("  \u{2502} 1 + {blanks}{}", "j".repeat(104)),
                "\u{6f22}W".to_string(),
            ]
        );
    }

    #[test]
    fn a_mark_right_after_a_tab_is_not_drawn_as_fxs_screen_does_not_draw_it() {
        // fx's walker writes a unit of no cells where its column is
        // (`full_transcript_screen.zig:4017-4034@481104fd`, `width > 0`
        // guarding only the wrap), and one right after a tab has no
        // character before it on fx's screen: `p5-transcript-diffwrap2`
        // `full` lines 15-19 show neither a U+FE0F nor a U+0301 that follows
        // a tab, whether the tab moved the column (`p      q`) or not
        // (`…k1Z`, `…meZ`), where one before a tab stays (`t́      u`).
        let blanks = " ".repeat(8);
        let k102 = "k".repeat(102);
        let rows = added(&format!("\t{k102}1\t\u{fe0f}Z"), 120);
        // The frame keeps every cell of each row: what the walker counts is
        // what the frame measures (`super::frame::clip`).
        for row in &rows {
            assert_eq!(super::super::frame::clip(row, 120), row, "{rows:?}");
        }
        assert_eq!(plain(&rows), [format!("  \u{2502} 1 + {blanks}{k102}1Z")]);
        let m102 = "m".repeat(102);
        assert_eq!(
            plain(&added(&format!("\t{m102}e\t\u{301}Z"), 120)),
            [format!("  \u{2502} 1 + {blanks}{m102}eZ")]
        );
        // After a tab on a full row: dropped, and `Z` over the `1`.
        let l103 = "l".repeat(103);
        assert_eq!(
            plain(&added(&format!("\t{l103}1\t\u{fe0f}ZW"), 120)),
            [format!("  \u{2502} 1 + {blanks}{l103}Z"), "W".to_string()]
        );
        // After a tab that moved the column, and before one.
        assert_eq!(
            plain(&added("p\t\u{301}q", 120)),
            ["  \u{2502} 1 + p       q"]
        );
        assert_eq!(
            plain(&added("r\t\u{fe0f}s", 120)),
            ["  \u{2502} 1 + r       s"]
        );
        assert_eq!(
            plain(&added("t\u{301}\tu", 120)),
            ["  \u{2502} 1 + t\u{301}       u"]
        );
    }

    #[test]
    fn a_mark_alone_after_a_character_that_ends_its_cluster_is_kept_after_a_tab() {
        // A tab counts only for the cluster right after it: once a character
        // has been written, a mark that stands as a cluster of its own --
        // after a soft hyphen, which ends a grapheme cluster (it is a
        // control to UAX #29, GB4/GB5) and which `terminal_safe_line` writes
        // as itself -- is kept, a cell of no width after the hyphen's cell,
        // as before the tab rule. The frame segments the row text the same
        // way and keeps every cell (`super::frame::clip`).
        let blanks = " ".repeat(8);
        let rows = added("\tx\u{ad}\u{301}y", 120);
        assert_eq!(
            plain(&rows),
            [format!("  \u{2502} 1 + {blanks}x\u{ad}\u{301}y")]
        );
        for row in &rows {
            assert_eq!(super::super::frame::clip(row, 120), row, "{rows:?}");
        }
    }

    #[test]
    fn a_files_line_is_spelled_as_fxs_append_terminal_safe_line_spells_it() {
        // (the file's line, the row's text, fx's line at 481104fd in
        // src/core/shared/text_utils.zig)
        let table: &[(&str, &str, &str)] = &[
            (
                "before\u{1b}[2Jcleared",
                "before\\x1b[2Jcleared",
                "ESC, a CSI: terminalSafeToken :645-646, writeByteEscape :675-686",
            ),
            (
                "\u{1b}]0;title\u{7}",
                "\\x1b]0;title\\x07",
                "an OSC and its BEL: :645-646",
            ),
            (
                "second \u{9b}line",
                "second \\u{009b}line",
                "C1 CSI U+009B: isNonPrintingCodepoint :704, writeCodepointEscape :688-701",
            ),
            ("osc \u{9d}x", "osc \\u{009d}x", "C1 OSC U+009D: :704"),
            ("del \u{7f}", "del \\x7f", "DEL: :645"),
            (
                "tab\there",
                "tab\there",
                "a tab stays: appendTerminalSafeLine :432-436",
            ),
            ("crlf line\r", "crlf line", "a trailing CR is dropped: :429"),
            ("two\r\r", "two\\x0d", "only one: :429, then :645"),
            ("mid\rline", "mid\\x0dline", "a CR inside the line: :645"),
            ("bidi \u{202e} x", "bidi \\u{202e} x", "U+202E: :706"),
            (
                "isolate \u{2066}x\u{2069}",
                "isolate \\u{2066}x\\u{2069}",
                "an isolate: :707",
            ),
            (
                "mark \u{200e}\u{200f}",
                "mark \\u{200e}\\u{200f}",
                "LRM, RLM: :705",
            ),
            ("zero\u{200b}width", "zero\\u{200b}width", "U+200B: :705"),
            ("line\u{2028}sep", "line\\u{2028}sep", "U+2028: :706"),
            ("\u{feff}bom", "\\u{feff}bom", "U+FEFF: :708"),
            (
                "é 한 😀 ⋯ \u{202e}",
                "é 한 😀 ⋯ \\u{202e}",
                "printables stay: :666",
            ),
            (
                "literal \\x1b",
                "literal \\x1b",
                "a backslash is itself: :648-649",
            ),
            // xfx's one addition: fx writes U+061C as itself (:703-708 has no
            // arm for it); it reorders as the marks above do.
            (
                "alm \u{61c}x",
                "alm \\u{061c}x",
                "U+061C: xfx names it (ctrl-o-arabic-letter-mark)",
            ),
        ];
        // A byte outside a valid UTF-8 sequence (:652-662) cannot be here:
        // the line is a `str`.
        for (line, row, why) in table {
            assert_eq!(terminal_safe_line(line), *row, "{why}");
        }
    }

    #[test]
    fn a_character_a_terminal_draws_wider_than_it_is_counted_is_named_in_a_files_line() {
        // `p5-ctrlo-wider-diff-fam`'s line 2: fx writes each as itself, and
        // tmux 3.7b and libghostty-vt draw the row with glyphs lost
        // (.prd/tui-phase5/receipts/ctrlo-wider/): named here, as the review
        // names them (`approval_view`'s `tamed`).
        let line =
            "fam \u{261d} \u{2e3a} \u{1f590} x\u{e0002}y a\u{fe0f}b \u{ad}\u{fe0f}c \u{2065}f end";
        let named = "fam \\u{261d} \\u{2e3a} \\u{1f590} x\\u{e0002}y a\\u{fe0f}b \u{ad}\\u{fe0f}c \\u{2065}f end";
        assert_eq!(terminal_safe_line(line), named);
        assert_eq!(detail_spelled(line, FOUR_CELLS), named);
        assert_eq!(detail_spelled(line, "\t"), named);
        // What both terminals draw at the two cells xfx counts stays: an
        // emoji base with its selector, a selector after one, a flag, a
        // keycap. (A joiner is fx's own `\u{200d}`, `isNonPrintingCodepoint`.)
        for kept in [
            "\u{261d}\u{fe0f} up",
            "\u{2600}\u{fe0f} sun",
            "\u{2764}\u{fe0f}",
            "\u{1f1f0}\u{1f1f7}",
            "#\u{fe0f}\u{20e3}",
        ] {
            assert_eq!(terminal_safe_line(kept), kept, "{kept:?}");
            assert_eq!(detail_spelled(kept, FOUR_CELLS), kept, "{kept:?}");
        }
        // A selector right after a tab is drawn nowhere by the row's walker,
        // as fx's is (`full_transcript_screen.zig:4017-4034@481104fd`); after
        // the four cells an argument's tab becomes, it follows a space.
        assert_eq!(terminal_safe_line("x\t\u{fe0f}y"), "x\t\u{fe0f}y");
        assert_eq!(detail_spelled("x\t\u{fe0f}y", "\t"), "x\t\u{fe0f}y");
        assert_eq!(
            detail_spelled("x\t\u{fe0f}y", FOUR_CELLS),
            "x    \\u{fe0f}y"
        );
        // Every scalar between two letters: named exactly when the table
        // holds it, where fx's spelling leaves it as itself.
        let mut wrong = Vec::new();
        for code in 0x20..0x11_0000u32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            if code == 0x7f || (0x80..=0x9f).contains(&code) || fx_names(code) || c == '\u{61c}' {
                continue;
            }
            let line = format!("a{c}b");
            let want = if super::super::drawn_wider::drawn_wider(c) {
                format!("a\\u{{{code:04x}}}b")
            } else {
                line.clone()
            };
            if terminal_safe_line(&line) != want || detail_spelled(&line, FOUR_CELLS) != want {
                wrong.push(format!("U+{code:04X}"));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    #[test]
    fn an_escape_sequence_in_an_answers_text_is_passed_over_whole() {
        // An answer's prose comes to `shown_event` rendered, with its colours
        // and its OSC 8 links (`markdown::Event::Text`): a link's target is
        // never rewritten, while the same glyph in its text is named.
        let link = |target: &str, text: &str| {
            format!("\u{1b}]8;;{target}\u{1b}\\{text}\u{1b}]8;;\u{1b}\\")
        };
        let target = "https://x.io/\u{261d}";
        assert_eq!(
            drawn_wider_named(&link(target, "\u{261d} up")),
            link(target, "\\u{261d} up")
        );
        // A colour between a glyph and a U+FE0F: the selector is not the
        // glyph's, so both are named, and the colour stands as it was.
        assert_eq!(
            drawn_wider_named("\u{1b}[1m\u{261d}\u{1b}[0m\u{fe0f}"),
            "\u{1b}[1m\\u{261d}\u{1b}[0m\\u{fe0f}"
        );
        // And an emoji base with its selector stays, inside a colour.
        assert_eq!(
            drawn_wider_named("\u{1b}[1m\u{261d}\u{fe0f}\u{1b}[0m"),
            "\u{1b}[1m\u{261d}\u{fe0f}\u{1b}[0m"
        );
    }

    #[test]
    fn every_code_point_to_u2100_and_past_it_is_spelled_as_fx_spells_it() {
        // fx's rule for one character of a line, written out here rather
        // than read from `terminal_safe_line` or `fx_names`, so a narrowed
        // range cannot pass itself (`terminalSafeToken`,
        // `text_utils.zig:643-667@481104fd`; `isNonPrintingCodepoint`,
        // `:703-708`): C0 and DEL `\xNN`; C1, U+200B-200F, U+2028-202E,
        // U+2060-206F and U+FEFF `\u{NNNN}`; a tab itself; and xfx's one
        // addition, U+061C.
        let fx = |c: char| -> String {
            let code = u32::from(c);
            if c == '\t' {
                "\t".to_string()
            } else if code < 0x20 || code == 0x7f {
                format!("\\x{code:02x}")
            } else if (0x80..=0x9f).contains(&code)
                || (0x200b..=0x200f).contains(&code)
                || (0x2028..=0x202e).contains(&code)
                || (0x2060..=0x206f).contains(&code)
                || code == 0xfeff
                || code == 0x061c
            {
                format!("\\u{{{code:04x}}}")
            } else {
                c.to_string()
            }
        };
        // Every code point to U+2100, then the byte-order mark and the
        // default-ignorable ones fx writes as themselves and tmux 3.7b draws
        // a cell wide (`approval_view`'s `default_ignorable`): those stay
        // raw here too, as fx's, and the painter counts them as fx does
        // (`super::super::wrap`'s `counted_as_upstream`, WIDTH-DISPUTED).
        let points = (0u32..=0x2100)
            .chain([0xfeff, 0x061c, 0x3164, 0xffa0])
            .chain(0xfff0..=0xfff8);
        let mut checked = 0;
        for code in points {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            // Between two letters, so a carriage return is not the one
            // that ends the line (that one is dropped, `:429`).
            let line = format!("a{c}b");
            assert_eq!(
                terminal_safe_line(&line),
                format!("a{}b", fx(c)),
                "U+{code:04X}"
            );
            checked += 1;
        }
        assert_eq!(checked, 0x2101 + 2 + 2 + 9);
    }

    #[test]
    fn the_boundarys_spelling_reads_back_to_the_files_text() {
        // `bounded_diff_side` is injective; `unspelled` is its inverse on a
        // line, over every scalar up to U+00FF and the marks fx names.
        let mut samples: Vec<String> = (0u32..=0xff)
            .filter_map(char::from_u32)
            .filter(|c| *c != '\n')
            .map(|c| format!("a{c}b"))
            .collect();
        samples.extend(
            [
                "\u{202e}",
                "\u{200b}",
                "\u{feff}",
                "\u{61c}",
                "\\",
                "\\\\",
                "\\t",
                "\\u{001B}",
                "x\\",
            ]
            .iter()
            .map(|s| (*s).to_string()),
        );
        for raw in samples {
            let spelled = crate::permission::bounded_diff_side(&raw);
            assert_eq!(unspelled(&spelled), raw, "{spelled:?}");
        }
        // What the boundary never writes is kept as it is, and spelled
        // safely after it.
        for (odd, kept) in [
            ("\\q", "\\q"),
            ("\\u{D800}", "\\u{D800}"),
            ("\\u{zz}", "\\u{zz}"),
            ("\\u{+41}", "\\u{+41}"),
            ("\\u{", "\\u{"),
            ("end\\", "end\\"),
        ] {
            assert_eq!(unspelled(odd), kept);
            assert_eq!(terminal_safe_line(&unspelled(odd)), kept);
        }
    }

    #[test]
    fn a_change_that_arrives_before_its_row_waits_for_it_and_a_refused_one_keeps_its_arguments() {
        let input = json!({"path": "a.txt", "old_string": "a", "new_string": "b"});
        let shown = crate::tools::mutate::EDIT_FILE.shown(&input);
        let mut record = record();
        record.observe(&UiEvent::ToolDetail {
            call_id: "e".into(),
            detail: Detail::Change(ApprovalDiff::of("a\n", "b\n")),
        });
        record.tool_started("e", &shown);
        record.tool_finished(
            "e",
            &finished(
                true,
                "",
                Outcome::Finished,
                Some(LineChanges {
                    added: 1,
                    removed: 1,
                }),
            ),
        );
        let made = plain(&record.rows(120, 40, DARK, None));
        assert!(
            made.iter().any(|row| row == "  \u{2502} 1 - a")
                && made.iter().any(|row| row == "  \u{2502} 1 + b"),
            "{made:?}"
        );

        let mut refused = self::record();
        refused.observe(&UiEvent::ToolDetail {
            call_id: "e".into(),
            detail: Detail::Arguments(arguments("edit_file", &input)),
        });
        refused.tool_started("e", &shown);
        refused.tool_finished("e", &finished(false, "denied", Outcome::Denied, None));
        let refused = plain(&refused.rows(120, 40, DARK, None));
        assert!(
            refused.iter().any(|row| row.contains("new_string: b")),
            "a change that was not made shows what was asked: {refused:?}"
        );
        assert!(!refused.iter().any(|row| row.contains("\u{2502} 1 +")));
    }

    #[test]
    fn a_file_change_says_nothing_under_its_row_but_a_refusal_of_its_own() {
        // `fx-fulltranscript-40x120-full`: `├ Edited a.txt +1 / -1` and its
        // diff, with no `Edited a.txt` sentence between them.
        let input = json!({"path": "a.txt", "old_string": "a", "new_string": "b"});
        let shown = crate::tools::mutate::EDIT_FILE.shown(&input);
        let said = |ok: bool, outcome: Outcome| {
            let mut record = record();
            record.tool_started("e", &shown);
            record.observe(&UiEvent::ToolDetail {
                call_id: "e".into(),
                detail: Detail::Result("the tool's sentence".into()),
            });
            record.tool_finished("e", &finished(ok, "the tool's sentence", outcome, None));
            screen(&record)
                .iter()
                .any(|row| row == "    the tool's sentence")
        };
        assert!(!said(true, Outcome::Finished), "a change that was made");
        assert!(!said(false, Outcome::Denied), "a change the user refused");
        assert!(!said(true, Outcome::Unchanged), "a change of nothing");
        assert!(said(false, Outcome::Finished), "a change the tool refused");
    }

    #[test]
    fn a_file_change_waiting_on_its_approval_has_no_entry_until_it_settles() {
        // The group draws no row for it (`fx-approvals-40x120-write-ask`), so
        // neither does this screen; it appears once it is decided.
        let input = json!({"path": "c.txt", "content": "x"});
        let mut record = record();
        record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
        assert!(screen(&record)[..39].iter().all(String::is_empty));
        record.tool_finished("w", &finished(false, "no", Outcome::Denied, None));
        assert_eq!(screen(&record)[0], "\u{2298} Denied c.txt");
    }

    #[test]
    fn a_call_still_running_when_its_turn_ends_is_cancelled_like_the_groups() {
        let mut record = record();
        record.tool_started("c", &command("sleep 30"));
        record.turn_over();
        let rows = screen(&record);
        assert_eq!(&rows[..3], ["\u{25aa} Cancelled sleep 30", TIME, ""]);
        // The group's own `▪ Cancelled …` line is the inline transcript's:
        // upstream's full screen does not repeat it (`fx-approvals-cc-40x120-full`).
        assert!(!rows.iter().any(|row| row.contains("What can")));
    }

    /// What each entry that shows something is, in order, and its moment:
    /// `/trace`'s names for them.
    fn entries(record: &FullTranscript) -> Vec<(&'static str, i64)> {
        record
            .traced(120, DARK)
            .0
            .iter()
            .filter(|entry| entry.rows.iter().any(|row| !row.trim().is_empty()))
            .map(|entry| (entry.kind, entry.at_ms))
            .collect()
    }

    fn kinds(record: &FullTranscript) -> Vec<&'static str> {
        entries(record).into_iter().map(|(kind, _)| kind).collect()
    }

    /// `chunks` through a presenter of their own, each fed at the moment
    /// beside it ([`FullTranscript::stamp_with`]) and the presenter finished
    /// at the last one's: a stream's clock, chunk by chunk.
    fn streamed(record: &mut FullTranscript, chunks: &[(i64, &str)]) {
        let mut processor = markdown::MarkdownProcessor::with_styles(markdown::ansi::Styles::new(
            markdown::theme::builtin(false),
        ));
        for (at, chunk) in chunks {
            record.stamp_with(Some(*at));
            for event in processor.feed(chunk) {
                record.presented(&event);
            }
        }
        for event in processor.finish() {
            record.presented(&event);
        }
        record.stamp_with(None);
    }

    #[test]
    fn the_text_after_a_code_block_a_table_or_a_rule_is_an_entry_of_its_own() {
        // fx's store makes each completed block an entry of its own
        // and opens a new assistant entry on the next text
        // (`store.zig:2955-3075`, `:3103-3150@481104fd`), of its own moment.
        for (kind, lead, block, tail) in [
            (
                "assistant code block",
                "Lead line.\n\n",
                "```sh\necho end\n```\n",
                "\nDone.\n",
            ),
            (
                "assistant table",
                "Before the table.\n\n",
                "| name | size |\n|---|---|\n| alpha | 1 |\n",
                "\nAfter the table.\n",
            ),
            (
                "assistant thematic rule",
                "Above the rule.\n\n",
                "---\n",
                "\nBelow the rule.\n",
            ),
        ] {
            let mut record = record();
            record.prompt("go");
            streamed(
                &mut record,
                &[(AT, lead), (AT + 100, block), (AT + 200, tail)],
            );
            let split = entries(&record);
            assert_eq!(
                split.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
                ["user", "assistant", kind, "assistant"]
            );
            // The text after it is of the moment the first of it came: the
            // blank line under the fence or the rule, or the one that ends
            // the table.
            assert_eq!((split[1].1, split[3].1), (AT, AT + 200), "{kind}");
            // One blank row on each side of the block.
            let rows = screen(&record);
            let first = rows
                .iter()
                .position(|row| *row == format!("  {}", lead.trim()))
                .expect("the text before it");
            let second = rows
                .iter()
                .position(|row| *row == format!("  {}", tail.trim()))
                .expect("the text after it");
            assert_eq!(rows[first + 1], "", "{kind}: {rows:#?}");
            assert_ne!(rows[first + 2], "", "{kind}: {rows:#?}");
            assert_eq!(rows[second - 1], "", "{kind}: {rows:#?}");
            assert_ne!(rows[second - 2], "", "{kind}: {rows:#?}");
        }
    }

    #[test]
    fn a_calls_line_is_right_under_an_answer_that_ends_in_a_block_too() {
        // `attachesBelow` (`full_transcript_screen.zig@v0.0.21`): a table, a
        // code block and a rule are the answer as much as its prose is; and a
        // run that is only line breaks, which an answer ends on after a block,
        // lays out as nothing and stands between nothing.
        let code = |text: &str| format!("```sh\n{text}\n```\n");
        for answer in [
            code("echo only"),
            format!("Lead line.\n\n{}\n\n", code("echo end")),
            "| a |\n|---|\n| 1 |\n".to_string(),
            "Above.\n\n---\n".to_string(),
        ] {
            let mut record = record();
            record.answer(&answer);
            record.called(call(answered(None)));
            let rows = screen(&record);
            let line = rows
                .iter()
                .position(|row| row.contains("model-a"))
                .expect("the call");
            assert_ne!(rows[line - 1], "", "{answer:?}: {rows:#?}");
        }
        // Two blocks with only a blank line between them stand one blank row
        // apart.
        let mut record = record();
        record.answer(&format!("{}\n{}", code("echo one"), code("echo two")));
        let rows = screen(&record);
        assert_eq!(rows[1], "  echo one");
        assert_eq!(rows[3], "", "{rows:#?}");
        assert_eq!(rows[5], "  echo two", "{rows:#?}");
        // Under a call that called tools and said nothing, or a notice, it
        // stands apart.
        let mut record = self::record();
        record.notice(&Notice::neutral("note", "x"));
        record.called(call(answered(None)));
        assert_eq!(screen(&record)[1], "");
    }

    #[test]
    fn the_run_after_a_block_carries_the_moment_of_its_first_text_line_breaks_included() {
        // fx's store stamps the new assistant entry when the first chunk
        // after the block lands, and what comes after joins it
        // (`store.zig:3141-3143`, `:3088-3095@481104fd`):
        // `fx-fulltranscript-response-split-40x120-full-block-first` heads
        // `Then text.` with the moment of the chunk that ended the block and
        // held the blank line under it, 60 ms before `Then text.` came. The
        // presenter gives that blank line up as text of its own.
        let mut processor = markdown::MarkdownProcessor::with_styles(markdown::ansi::Styles::new(
            markdown::theme::builtin(false),
        ));
        let events = processor.feed("```sh\nx\n```\n\nDo");
        assert!(
            matches!(
                &events[..],
                [markdown::Event::CodeBlock(_), markdown::Event::Text(text)] if text == "\n"
            ),
            "{events:?}"
        );
        let mut record = record();
        record.prompt("go");
        streamed(
            &mut record,
            &[
                (AT, "Lead.\n\n```sh\nx\n```\n"),
                (AT + 100, "\n"),
                (AT + 200, "Done.\n"),
            ],
        );
        assert_eq!(
            entries(&record).last(),
            Some(&("assistant", AT + 100)),
            "{:?}",
            entries(&record)
        );
        // After a call a line break opens nothing; after a block it opens the
        // run, which lays out as nothing until prose joins it.
        let mut record = self::record();
        record.prompt("go");
        streamed(&mut record, &[(AT, "```sh\nx\n```\n"), (AT + 100, "\n\n")]);
        assert_eq!(kinds(&record), ["user", "assistant code block"]);
    }

    #[test]
    fn where_the_answer_splits_is_the_same_however_it_was_chunked() {
        // fx's presenter puts each line together byte by byte and completes
        // a block on the line that ends it (`pushWithCompletions`,
        // `assistant_presentation.zig:202-220@481104fd`), so the chunks move
        // only the moments, not where the answer splits.
        let answer = "Lead **bold** line.\n\n```sh\necho one\n```\n\nMiddle.\n\n\
                      | a | b |\n|---|---|\n| 1 | 2 |\nAfter the table.\n\n---\n\nLast line.";
        let mut whole = record();
        whole.answer(answer);
        let mut bytes = record();
        let chars: Vec<String> = answer.chars().map(String::from).collect();
        let chunks: Vec<(i64, &str)> = chars.iter().map(|c| (AT, c.as_str())).collect();
        streamed(&mut bytes, &chunks);
        let rows = screen(&whole);
        assert_eq!(rows, screen(&bytes));
        assert_eq!(
            kinds(&whole),
            [
                "assistant",
                "assistant code block",
                "assistant",
                "assistant table",
                "assistant",
                "assistant thematic rule",
                "assistant"
            ],
            "{rows:#?}"
        );
        assert_eq!(kinds(&whole), kinds(&bytes));
    }

    #[test]
    fn trace_names_an_answers_blocks_as_upstream_does() {
        // `writeTranscriptTimeline`'s names (`app_commands.zig:2684-2687@481104fd`),
        // each block an entry of its own with its own moment; a run that is
        // only line breaks lists nothing, as upstream skips an entry whose
        // text is empty after filtering.
        let mut record = record();
        record.prompt("go");
        streamed(
            &mut record,
            &[
                (AT, "Lead.\n\n```sh\nx\n```\n"),
                (AT + 1, "\nMiddle.\n\n| a |\n|---|\n| 1 |\n"),
                (AT + 2, "\nAfter.\n\n---\n"),
                (AT + 3, "\nLast."),
            ],
        );
        assert_eq!(
            entries(&record),
            [
                ("user", AT),
                ("assistant", AT),
                ("assistant code block", AT),
                ("assistant", AT + 1),
                ("assistant table", AT + 2),
                ("assistant", AT + 2),
                ("assistant thematic rule", AT + 2),
                ("assistant", AT + 3),
            ]
        );
    }

    #[test]
    fn an_indented_code_block_and_a_block_the_stream_ends_split_the_answer_as_fences_do() {
        // fx's presenter completes an indented code block on the first line
        // that is neither blank nor indented, and hands that line on as
        // text (`assistant_presentation.zig:283-286@481104fd`); at the
        // stream's end it completes a table or a code block still open
        // (`:254-256`). Each is an entry of its own, as a fenced block is.
        let mut record = record();
        record.prompt("go");
        streamed(
            &mut record,
            &[
                (AT, "Lead line.\n\n"),
                (AT + 100, "    indented code\n\n"),
                (AT + 200, "After the code.\n"),
            ],
        );
        // The block completes on the line after it, so the run after it
        // opens, and is stamped, with that line.
        assert_eq!(
            entries(&record),
            [
                ("user", AT),
                ("assistant", AT),
                ("assistant code block", AT + 200),
                ("assistant", AT + 200)
            ]
        );
        // A fence the stream never closes, and a table the stream ends: each
        // a block of its own at the finish, under the run before it.
        for (case, tail, kind) in [
            ("code", "```sh\necho open", "assistant code block"),
            (
                "table",
                "| a | b |\n|---|---|\n| 1 | 2 |",
                "assistant table",
            ),
        ] {
            let mut record = self::record();
            record.prompt("go");
            streamed(&mut record, &[(AT, "Lead line.\n\n"), (AT + 100, tail)]);
            assert_eq!(kinds(&record), ["user", "assistant", kind], "{case}");
        }
    }

    #[test]
    fn the_rows_around_a_block_are_one_blank_row_each_as_the_document_has_them() {
        // Blank rows included: one between the lead and the block, one
        // between the block and the next run, none doubled where an
        // entry lays out as nothing (`renderedBlockHasContent`,
        // `transcript_blocks.zig:2114@481104fd`).
        let mut record = record();
        record.prompt("go");
        record
            .answer("Lead line.\n\n```sh\necho one\n```\n\n```sh\necho two\n```\n\nLast line.\n\n");
        // The summary as the shell hands it over, its gutter included.
        record.usage("  0s (\u{2191}1 \u{2193}2)");
        let rows = screen(&record);
        let rule = |n: usize| format!("  {}", "\u{2500}".repeat(n));
        assert_eq!(
            rows[..16],
            [
                "\u{2503} go".to_string(),
                "  Oct 6 14:43:50".to_string(),
                String::new(),
                "  Lead line.".to_string(),
                String::new(),
                "  \u{2500} sh \u{2500}\u{2500}\u{2500}".to_string(),
                "  echo one".to_string(),
                rule(8),
                String::new(),
                "  \u{2500} sh \u{2500}\u{2500}\u{2500}".to_string(),
                "  echo two".to_string(),
                rule(8),
                String::new(),
                "  Last line.".to_string(),
                String::new(),
                "  Turn \u{b7} 14:43:50 \u{b7} 0s (\u{2191}1 \u{2193}2)".to_string(),
            ],
            "{rows:#?}"
        );
    }

    #[test]
    fn an_entry_that_lays_out_as_nothing_is_no_place_to_hold_a_reader_as_upstreams_is_not() {
        // fx marks where an entry starts when it writes its header
        // (`before_entry` after the separator, `transcript_blocks.zig:
        // 2116-2117@481104fd`) and where its projection hides one, a call
        // its group draws elsewhere (`:2087-2090`; `skipEntry`,
        // `full_transcript_screen.zig:5886-5897`), but not where an entry
        // renders nothing (`transcript_blocks.zig:2114`, `continue` before
        // `before_entry`): the line breaks an answer ends on after a block. So a reader on the
        // blank row under that block is in the block, that many rows down,
        // and a width change that re-wraps the block keeps them there
        // (`select_visual_offset`), not on the separator. A file change
        // while it runs lays out as nothing here and has no row in fx yet
        // (`super::toolgroup`'s `Call::visible`): no place either.
        let wide = format!("```sh\n{}\n```\n\n", "echo wide words ".repeat(12));
        for case in ["line breaks", "a running write"] {
            let mut record = record();
            record.prompt("go");
            if case == "line breaks" {
                record.answer(&format!("Lead line.\n\n{wide}"));
            } else {
                record.answer(&format!("Lead line.\n\n{}", wide.trim_end()));
                let input = json!({"path": "a.txt", "content": "x"});
                record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
            }
            record.usage("  0s (\u{2191}1 \u{2193}2)");
            record.prompt("more");
            record.answer(
                &(1..=60)
                    .map(|n| format!("- filler {n}\n"))
                    .collect::<String>(),
            );
            record.open();
            let at_120 = plain(&record.all_rows(120, DARK));
            let block = at_120
                .iter()
                .position(|row| row.starts_with("  \u{2500} sh "))
                .expect("the block's top");
            let tall = at_120[block..]
                .iter()
                .position(String::is_empty)
                .expect("the blank row under the block");
            let view = record.view.as_ref().expect("open");
            view.reading.set(Reading {
                scroll_rows: block + tall,
                follow_tail: false,
                ..Reading::default()
            });
            let before = screen(&record);
            assert_eq!(before[0], "", "{case}: {before:#?}");
            assert!(before[1].starts_with("  Turn"), "{case}: {before:#?}");
            let at_60 = plain(&record.all_rows(60, DARK));
            let block_60 = at_60
                .iter()
                .position(|row| row.starts_with("  \u{2500} sh "))
                .expect("the block's top at 60");
            let tall_60 = at_60[block_60..]
                .iter()
                .position(String::is_empty)
                .expect("the blank row under the block at 60");
            assert!(
                tall_60 > tall,
                "{case}: the block re-wraps taller: {tall} -> {tall_60}"
            );
            let narrow = screen_at(&record, 60);
            assert_eq!(narrow[0], at_60[block_60 + tall], "{case}: {narrow:#?}");
            assert_ne!(narrow[0], "", "{case}: {narrow:#?}");
        }
    }

    #[test]
    fn a_call_is_a_line_of_its_own_whatever_stands_between_it_and_the_next() {
        let mut record = record();
        record.tool_started("a", &read("a.txt"));
        record.notice(&Notice::neutral("note", "between"));
        record.tool_started("b", &read("b.txt"));
        record.answer("text\n");
        record.tool_started("c", &read("c.txt"));
        let rows = screen(&record);
        let lines: Vec<&String> = rows
            .iter()
            .filter(|row| row.starts_with('\u{25cf}'))
            .collect();
        assert_eq!(
            lines,
            [
                "\u{25cf} Reading a.txt",
                "\u{25cf} Reading b.txt",
                "\u{25cf} Reading c.txt"
            ]
        );
        // Line breaks alone open no answer.
        let mut record = self::record();
        record.tool_started("a", &read("a.txt"));
        record.answer("\n");
        record.tool_started("b", &read("b.txt"));
        assert_eq!(kinds(&record), ["tool", "tool"]);
    }

    #[test]
    fn a_notice_is_a_grey_line_after_its_time_and_an_error_says_so_first() {
        // `appendNoticeLines` (`full_transcript_screen.zig@v0.0.21`): no glyph
        // here, its later lines and its wrapped rows four columns in.
        let mut record = record();
        record.notice(&Notice::neutral("status", "model=a\nmode=auto"));
        record.notice(&Notice::error("system", "it broke"));
        record.notice(&Notice::warning("", "bare \u{261d}"));
        let rows = screen(&record);
        assert_eq!(
            &rows[..7],
            [
                "  14:43:50 \u{b7} status: model=a",
                "    mode=auto",
                "",
                "  Error \u{b7} 14:43:50 \u{b7} system: it broke",
                "",
                "  14:43:50 \u{b7} bare \\u{261d}",
                "",
            ]
        );
        let narrow = screen_at(&record, 24);
        assert_eq!(
            &narrow[..4],
            [
                "  14:43:50 \u{b7} status:",
                "    model=a",
                "    mode=auto",
                "",
            ]
        );
        // The document's own shape in a report.
        assert_eq!(
            record.traced(120, DARK).0[1].rows,
            ["\u{2717} system: it broke"]
        );
    }

    #[test]
    fn the_session_record_says_what_a_launch_put_together() {
        // `fx-fulltranscript-40x120-full-pgup`: the tool list cut at eight.
        let notice = session_record(
            "gateway",
            "fake/model-a",
            &["a", "b", "c", "d", "e", "f", "g", "h", "i"],
            &[],
            3_374,
        );
        assert_eq!(notice.tone, Tone::Neutral);
        assert_eq!(notice.topic, "session");
        assert_eq!(
            notice.body,
            "provider: gateway \u{b7} model: fake/model-a \u{b7} effort: auto\n\
             system prompt: 3374 bytes\n\
             tools the model can use: 9 (a, b, c, d, e, f, g, h, +1 more)\n\
             skills: still loading\n\
             MCP servers: none"
        );
        assert!(session_record("llmux", "m", &["a"], &[], 1)
            .body
            .contains("\ntools the model can use: 1 (a)\n"));
    }

    #[test]
    fn a_request_beside_the_turns_is_reported_as_theirs_are() {
        // What `/trace` lists of a title's request (`super::titles`).
        let status = |status, retry_after| {
            network_record(
                "gateway",
                "m",
                9,
                &Err(ProviderError::Status {
                    subject: crate::gateway::GATEWAY_SUBJECT,
                    status,
                    body: "busy".to_string(),
                    retryable: true,
                    retry_after,
                }),
            )
            .expect("a refusal is a request made")
        };
        let refused = status(429, Some(std::time::Duration::from_secs(3)));
        assert_eq!(refused.tone, Tone::Warning);
        assert_eq!(refused.topic, "network");
        assert_eq!(
            refused.body,
            "provider: gateway \u{b7} model: m \u{b7} 9ms\nfailed: rate_limited \u{b7} retry after: 3s"
        );
        assert!(status(503, None).body.ends_with("\nfailed: unavailable"));
        // One that never left is none.
        let header = Err(ProviderError::InvalidHeader { name: "x" });
        assert_eq!(network_record("gateway", "m", 1, &header), None);
    }

    #[test]
    fn a_report_lists_a_turns_requests_apart_with_the_providers_own_words() {
        let mut record = record();
        record.full_detail(Notice::neutral("session", "only this screen's"));
        record.prompt("hi");
        record.called(call(failed(Some(2))));
        record.answer("hello\n");
        record.called(call(answered(Some(2))));
        let (timeline, requests) = record.traced(120, DARK);
        assert_eq!(
            timeline.iter().map(|entry| entry.kind).collect::<Vec<_>>(),
            ["user", "assistant"]
        );
        assert_eq!(requests.len(), 2);
        assert!(requests[0].problem && !requests[1].problem);
        assert_eq!(
            requests[0].rows,
            [
                "! network: provider: gateway \u{b7} model: fake/model-a \u{b7} 300ms",
                "  failed: server_error",
                "  HTTP 500 \u{b7} upstream exploded",
            ]
        );
        assert_eq!(
            requests[1].rows[1..],
            ["  finish: stop", "  tokens: 1200 in \u{b7} 40 out"]
        );
    }

    #[test]
    fn what_only_this_screen_says_stands_where_it_was_said() {
        let mut record = record();
        record.welcome();
        record.full_detail(session_record("gateway", "m", &["read_file"], &[], 9));
        record.prompt("hi");
        record.full_detail(Notice::warning("skills", "one was skipped"));
        record.answer("hello\n");
        let rows = screen(&record);
        assert!(rows[0].contains("Run /help for commands"), "{rows:?}");
        assert_eq!(
            &rows[1..13],
            [
                "",
                "  14:43:50 \u{b7} session: provider: gateway \u{b7} model: m \u{b7} effort: auto",
                "    system prompt: 9 bytes",
                "    tools the model can use: 1 (read_file)",
                "    skills: still loading",
                "    MCP servers: none",
                "",
                "\u{2503} hi",
                "  Oct 6 14:43:50",
                "",
                "  14:43:50 \u{b7} skills: one was skipped",
                "",
            ]
        );
        assert_eq!(rows[13], "  hello");
        // A reset starts a record with none.
        assert!(!screen(&FullTranscript::with_clock(fixed))
            .iter()
            .any(|row| row.contains("session:")));
    }

    /// A change made before a resume has its diff in the log beside its
    /// result, and the replayed record shows it as the live one did.
    #[test]
    fn a_replayed_change_shows_the_diff_the_log_kept() {
        let input = json!({"path": "a.txt", "old_string": "a", "new_string": "b"});
        let steps = vec![
            TurnStep::Assistant {
                text: String::new(),
                tool_calls: vec![crate::session::RecordedToolCall {
                    id: "e".into(),
                    name: "edit_file".into(),
                    input: input.clone(),
                }],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
            TurnStep::ToolResult {
                images: Vec::new(),
                call_id: "e".into(),
                tool: "edit_file".into(),
                ok: true,
                output: "Edited a.txt".into(),
                ending: None,
                lines: Some(crate::session::LineCounts {
                    added: 1,
                    removed: 1,
                }),
                change: Some(crate::session::RecordedChange {
                    before: "a\n".into(),
                    after: "b\n".into(),
                    first_line: 1,
                    lines_below: 0,
                }),
            },
        ];
        let details = details_of(&steps, &[AT, AT + 4_000]);
        assert_eq!(
            details.last(),
            Some(&(
                "e".to_string(),
                Detail::Change(ApprovalDiff::of("a\n", "b\n"))
            ))
        );
        // Replayed, the change's own result is listed above its diff, as
        // upstream's replay hands the recorded output to the call's detail
        // (`attachHistoricalToolDetailResolved`, `transcript/runtime.zig:
        // 5762-5829`; `fx-resume-tools-40x120-ctrl-o-up1`: `edited a.txt
        // (41 bytes)`, a blank row, the diff) -- where a live one shows the
        // diff alone (`-live-ctrl-o-up1`).
        let replayed = |replaying: bool| {
            let mut record = record();
            record.replay(replaying);
            for (call_id, detail) in details.clone() {
                record.observe(&UiEvent::ToolDetail { call_id, detail });
            }
            record.tool_started("e", &crate::tools::mutate::EDIT_FILE.shown(&input));
            record.tool_finished(
                "e",
                &finished(
                    true,
                    "",
                    Outcome::Finished,
                    Some(LineChanges {
                        added: 1,
                        removed: 1,
                    }),
                ),
            );
            record.replay(false);
            plain(&record.rows(120, 40, DARK, None))
        };
        let rows = replayed(true);
        let edited = rows
            .iter()
            .position(|row| row.ends_with("Edited a.txt +1 / -1"))
            .expect("the row");
        assert_eq!(
            &rows[edited..edited + 6],
            [
                "\u{25cf} Edited a.txt +1 / -1",
                "    14:43:54",
                "    Edited a.txt",
                "",
                "  \u{2502} 1 - a",
                "  \u{2502} 1 + b",
            ]
        );
        let rows = replayed(false);
        assert!(
            !rows.iter().any(|row| row == "    Edited a.txt"),
            "a live change listed its result: {rows:?}"
        );
        assert!(rows.iter().any(|row| row == "  \u{2502} 1 + b"), "{rows:?}");
    }

    #[test]
    fn a_replayed_turn_carries_the_times_the_log_has_and_its_calls_details() {
        // The entry point a resumed session fills the record through:
        // `details_of` over the log's steps, and `stamp_with` its times.
        let steps = vec![
            TurnStep::Assistant {
                text: String::new(),
                tool_calls: vec![crate::session::RecordedToolCall {
                    id: "c".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a.txt"}),
                }],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            },
            TurnStep::ToolResult {
                call_id: "c".into(),
                tool: "read_file".into(),
                ok: true,
                output: "<path>a.txt</path>\n<content>\n1\tsaved line\n</content>".into(),
                images: Vec::new(),
                ending: None,
                lines: None,
                change: None,
            },
            TurnStep::ToolFeedback {
                call_id: "c".into(),
                text: "fine".into(),
            },
        ];
        let details = details_of(&steps, &[1_790_899_200_000, 1_790_899_200_500, 0]);
        assert_eq!(
            details,
            vec![
                (
                    "c".to_string(),
                    Detail::Arguments(vec![Argument {
                        name: "path".into(),
                        value: "a.txt".into(),
                        text: true,
                    }])
                ),
                ("c".to_string(), Detail::Result("1    saved line".into())),
                ("c".to_string(), Detail::At(1_790_899_200_500)),
            ]
        );

        let mut record = record();
        for (call_id, detail) in details {
            record.observe(&UiEvent::ToolDetail { call_id, detail });
        }
        // 2026-10-02 00:00:00.000 UTC, then a second later.
        record.stamp_with(Some(1_790_899_200_000));
        record.prompt("read it");
        record.tool_started("c", &read("a.txt"));
        record.tool_finished("c", &finished(true, "", Outcome::Finished, None));
        // The call is of its result's own moment, not of the turn's.
        assert_eq!(record.entries[1].at_ms, 1_790_899_200_500);
        record.stamp_with(Some(1_790_899_201_000));
        record.answer("done\n");
        record.stamp_with(None);
        record.notice(&Notice::neutral("now", "live"));
        let rows = screen(&record);
        assert_eq!(
            &rows[..10],
            [
                "\u{2503} read it",
                "  Oct 2 00:00:00",
                "",
                "\u{25cf} Read a.txt",
                "    00:00:00",
                "    1    saved line",
                "",
                "  done",
                "",
                "  Oct 6 14:43:50 \u{b7} now: live",
            ]
        );
    }

    #[test]
    fn an_answered_question_is_laid_out_again_at_each_width() {
        // The batch is kept and not its rows (`question_resolution.zig@v0.0.21`,
        // `fx-question-markdown-40x120-ctrlo-120`, `-ctrlo-60`).
        let mut record = record();
        record.prompt("ask me");
        let answers = [SavedAnswer {
            question: "Pick **one**:\n- the engine that the nightly import job writes to"
                .to_string(),
            answer: "SQLite, on the fast local disk".to_string(),
        }];
        record.answered(None, &answers);
        let rows = |cols: u16| record_at(&record, cols)[3..].to_vec();
        assert_eq!(
            rows(80)[..3],
            [
                "  1) Pick one:",
                "     • the engine that the nightly import job writes to",
                "     SQLite, on the fast local disk",
            ]
        );
        assert_eq!(
            rows(32)[..5],
            [
                "  1) Pick one:",
                "     • the engine that the ",
                "       nightly import job ",
                "       writes to",
                "     SQLite, on the fast local",
            ]
        );
    }

    #[test]
    fn a_questions_call_has_a_line_when_it_came_back_and_a_replayed_one_the_answers() {
        // Live, `fx-p5-transcript-question-40x120-full-120`: `● Asked` with
        // what was asked and what came back, then the answers. Replayed,
        // `fx-p5-question-resume-ctrlo-40x120-resumed-ctrlo`: the answers, and
        // the same under them; and a batch that was refused, the line alone.
        let question = json!({"questions": []});
        let shown = ASK_USER_QUESTION.shown(&question);
        let detail = |record: &mut FullTranscript, id: &str, said: &str| {
            for detail in [
                Detail::Arguments(arguments("ask_user_question", &question)),
                Detail::Result(said.to_string()),
            ] {
                record.observe(&UiEvent::ToolDetail {
                    call_id: id.into(),
                    detail,
                });
            }
        };
        let answers = [SavedAnswer {
            question: "Which?".to_string(),
            answer: "This".to_string(),
        }];
        let under = ["    questions: []", TIME, "    said"];
        let resolved = ["  1) Which?", "     This"];

        let mut live = record();
        live.tool_started("q", &shown);
        assert_eq!(live.measure(120, DARK).0, 0, "it is still being asked");
        live.answered(None, &answers);
        detail(&mut live, "q", "said");
        live.tool_finished("q", &finished(true, "", Outcome::Finished, None));
        let rows = screen(&live);
        assert_eq!(rows[0], "\u{25cf} Asked");
        assert_eq!(&rows[1..4], under);
        assert_eq!(&rows[5..7], resolved);

        let mut replayed = record();
        detail(&mut replayed, "q", "said");
        detail(&mut replayed, "r", "refused");
        replayed.answered(Some("q"), &answers);
        replayed.asked("r");
        let rows = screen(&replayed);
        assert_eq!(&rows[..2], resolved);
        assert_eq!(&rows[2..5], under);
        assert_eq!(rows[6], "\u{25cf} Asked");
        assert_eq!(rows[9], "    refused");
    }

    #[test]
    fn a_block_wider_than_a_narrowed_screen_runs_on_to_the_next_row() {
        // fx v0.0.16 keeps the rows it composed at the width of the moment
        // and walks a row wider than the screen onto the next one, cell by
        // cell and in its colours, as a terminal wraps it
        // (`ProjectionRowWalker.appendWithSoftWrapPrefix`,
        // `full_transcript_screen.zig:3968-4039@481104fd`).
        let question = "  1) Which of the two storage engines should the nightly import job write its staging tables into before it runs the";
        let mut record = record();
        record.prompt("pick a storage engine");
        record.block(
            &[
                (question.to_string(), DocumentRow::Plain),
                ("     checks?".to_string(), DocumentRow::Plain),
                (
                    format!("{}     Postgres{} with the log", DARK.dim(), DARK.reset()),
                    DocumentRow::Answer,
                ),
            ],
            Mode::Dark,
        );
        let rows = record_at(&record, 60);
        assert_eq!(
            &rows[3..7],
            [
                &question[..60],
                &question[60..],
                "     checks?",
                "     Postgres with the log",
            ]
        );
        assert!(!rows.concat().contains('\u{2026}'));
        // A colour in force where a row runs on is in force on the next.
        let painted = record.rows(20, 40, DARK, None);
        let at = plain(&painted)
            .iter()
            .position(|row| row == "     Postgres with t")
            .expect("the resolution's third row");
        assert!(painted[at].starts_with(DARK.dim()), "{:?}", painted[at]);
        assert_eq!(plain(&painted)[at + 1], "he log");
        for row in &painted {
            assert!(wrap::width(row) <= 20, "{row:?}");
        }
    }

    #[test]
    fn details_that_arrive_before_the_calls_row_wait_for_it_and_die_with_the_turn() {
        let mut record = record();
        record.observe(&UiEvent::ToolDetail {
            call_id: "x".into(),
            detail: Detail::Result("early".into()),
        });
        record.tool_started("x", &read("a.txt"));
        assert!(screen(&record).contains(&"    early".to_string()));

        let mut record = self::record();
        record.observe(&UiEvent::ToolDetail {
            call_id: "never".into(),
            detail: Detail::Result("orphan".into()),
        });
        record.turn_over();
        record.tool_started("never", &read("a.txt"));
        assert!(!screen(&record).iter().any(|row| row.contains("orphan")));
    }

    #[test]
    fn it_opens_at_the_tail_and_the_keys_page_scroll_and_close_as_upstreams() {
        let mut record = record();
        for index in 0..60 {
            record.notice(&Notice::neutral("n", format!("{index}")));
        }
        record.open();
        // 60 notices of a row plus a blank between: 119 rows, 38 shown.
        assert_eq!(record.measure(120, DARK).0, 119);
        let top = |record: &FullTranscript| screen(record)[0].clone();
        let at_tail = top(&record);
        assert_eq!(screen(&record)[37], "  14:43:50 \u{b7} n: 59");

        assert_eq!(record.key(Action::PageUp, 120, 40, DARK), Reply::Moved);
        let page_up = screen(&record);
        // A page is the 38 rows the screen shows: from row 81, the tail's
        // first, to row 43.
        let offset =
            |record: &FullTranscript| record.view.as_ref().unwrap().reading.get().scroll_rows;
        assert_eq!(offset(&record), 119 - 38 - 38);
        assert_eq!(record.key(Action::Up, 120, 40, DARK), Reply::Moved);
        assert_eq!(offset(&record), 119 - 38 - 38 - 3);
        assert_eq!(record.key(Action::Down, 120, 40, DARK), Reply::Moved);
        assert_eq!(screen(&record), page_up);
        assert_eq!(record.key(Action::PageUp, 120, 40, DARK), Reply::Moved);
        assert_eq!(record.key(Action::PageUp, 120, 40, DARK), Reply::Moved);
        assert_eq!(screen(&record)[0], "  14:43:50 \u{b7} n: 0");
        // Past the head is held: the key is the screen's, and it moves nothing.
        assert_eq!(record.key(Action::PageUp, 120, 40, DARK), Reply::Held);
        assert_eq!(record.key(Action::Up, 120, 40, DARK), Reply::Held);
        for _ in 0..3 {
            record.key(Action::PageDown, 120, 40, DARK);
        }
        assert_eq!(top(&record), at_tail);
        assert_eq!(record.key(Action::PageDown, 120, 40, DARK), Reply::Held);
        // Left and Right keep the screen where it is (`navigate`), and a
        // redraw does nothing (`.redraw => {}`).
        for action in [Action::Left, Action::Right, Action::Redraw] {
            assert_eq!(record.key(action, 120, 40, DARK), Reply::Held);
        }
        // Everything upstream's map does not name is its composer's
        // (`input_full_transcript_runtime.zig:147-175`): Home and End too.
        for action in [
            Action::Home,
            Action::End,
            Action::Submit,
            Action::Tab,
            Action::Backspace,
            Action::Eof,
            Action::PasteStart,
            Action::ControlP,
        ] {
            assert_eq!(
                record.key(action, 120, 40, DARK),
                Reply::Unbound,
                "{action:?}"
            );
        }
        for action in [Action::ToggleTranscript, Action::Escape, Action::Cancel] {
            assert_eq!(record.key(action, 120, 40, DARK), Reply::Close);
        }
    }

    #[test]
    fn rows_added_under_a_screen_scrolled_up_do_not_move_it_and_at_the_tail_they_are_followed() {
        let mut record = record();
        for index in 0..30 {
            record.notice(&Notice::neutral("n", format!("{index}")));
        }
        record.open();
        record.key(Action::PageUp, 120, 40, DARK);
        let before = screen(&record);
        record.notice(&Notice::neutral("n", "late"));
        assert_eq!(screen(&record), before, "the screen moved under the reader");
        // Back down to the tail, which the rows that arrived moved a page and
        // three rows away.
        while record.key(Action::PageDown, 120, 40, DARK) == Reply::Moved {}
        record.notice(&Notice::neutral("n", "later"));
        assert_eq!(screen(&record)[37], "  14:43:50 \u{b7} n: later");
    }

    #[test]
    fn a_short_record_is_drawn_from_the_top() {
        let mut record = record();
        record.prompt("hi");
        record.open();
        let rows = screen(&record);
        assert_eq!(&rows[..2], ["\u{2503} hi", "  Oct 6 14:43:50"]);
        assert!(rows[2..39].iter().all(String::is_empty));
        assert_eq!(record.key(Action::PageUp, 120, 40, DARK), Reply::Held);
    }

    #[test]
    fn a_command_result_is_its_streams_and_a_status_that_was_not_a_clean_exit() {
        // `crate::tools::terminal`'s frame, as `Outcome::into_result` writes
        // it, tags escaped.
        let framed = "<command>echo &lt;b&gt;</command>\n<cwd>.</cwd>\n<exit_code>3</exit_code>\n<stdout>\na &lt;b&gt; &amp; c\n</stdout>\n<stderr>\nerr\n</stderr>\n";
        assert_eq!(
            result("terminal", framed),
            Detail::Command {
                output: "a <b> & c\nerr".into(),
                status: Some("exit code 3".into()),
            }
        );
        let clean = "<command>ls</command>\n<cwd>.</cwd>\n<exit_code>0</exit_code>\n<stdout>\n</stdout>\n<stderr>\n</stderr>\n";
        assert_eq!(
            result("terminal", clean),
            Detail::Command {
                output: String::new(),
                status: None,
            }
        );
        let killed = "<command>x</command>\n<cwd>.</cwd>\n<signal>9</signal>\n<stdout>\n</stdout>\n<stderr>\n</stderr>\n";
        assert_eq!(
            result("terminal", killed),
            Detail::Command {
                output: String::new(),
                status: Some("signal 9".into()),
            }
        );
        // One still running shows what it printed so far: its row says the
        // rest, and the id and the sentence after it are the model's.
        let running = "<command>x</command>\n<cwd>.</cwd>\n<session_id>cmd-1</session_id>\n\
                       <running_ms>900</running_ms>\n<stdout>\nup\n</stdout>\n<stderr>\n\
                       </stderr>\n... [the command is still running; action wait]\n";
        assert_eq!(
            result("terminal", running),
            Detail::Command {
                output: "up".into(),
                status: None,
            }
        );
        // A refusal is not in that frame and is shown as itself.
        assert_eq!(
            result("terminal", "terminal did not run the command: no"),
            Detail::Result("terminal did not run the command: no".into())
        );
    }

    #[test]
    fn a_long_commands_end_and_its_errors_are_on_the_screen() {
        // What `terminal` reports of a command that printed past its bound on
        // both streams: 64 KiB of each, the gap said, the end last.
        let stream = |name: &str| {
            let half = format!("{name} a line\n").repeat(3000);
            format!("{half}[... 363358 bytes truncated ...]\n{half}{name} the last line\n")
        };
        let (stdout, stderr) = (stream("out"), stream("err"));
        assert!(stdout.len() > 64 * 1024, "{}", stdout.len());
        let framed = format!(
            "<command>make</command>\n<cwd>.</cwd>\n<exit_code>2</exit_code>\n<stdout>\n{stdout}</stdout>\n<stderr>\n{stderr}</stderr>\n"
        );
        assert_eq!(
            result("terminal", &framed),
            Detail::Command {
                output: format!("{stdout}{stderr}").trim_end().to_string(),
                status: Some("exit code 2".into()),
            }
        );
        // And one whose every byte is spelled as four: what the screen adds in
        // spelling a stream takes nothing of it away.
        let zeros = "\0".repeat(28 * 1024);
        let framed = format!(
            "<command>x</command>\n<cwd>.</cwd>\n<exit_code>0</exit_code>\n<stdout>\n{zeros}\n[... 934464 bytes truncated ...]\n{zeros}\n</stdout>\n<stderr>\n{zeros}\nthe last line\n</stderr>\n"
        );
        let Detail::Command { output, .. } = result("terminal", &framed) else {
            panic!("not a command");
        };
        assert!(output.contains("\n[... 934464 bytes truncated ...]\n"));
        assert!(output.ends_with("\\x00\nthe last line"));
    }

    #[test]
    fn a_sequence_the_cut_would_split_does_not_take_the_end_off_the_screen() {
        // A title or a link with no end is read as the rest of the stream.
        let link = "\u{1b}]8;;file:/a/b\u{1b}\\b\u{1b}]8;;\u{1b}\\ \u{1b}[38;5;12mc\u{1b}[0m";
        for at in 2048 - link.len()..=2048 {
            let printed = format!("{}{link}{}the end\n", ".".repeat(at), " .".repeat(4000));
            let cut = HeadTail::of(printed.as_bytes(), 4096).fitted(usize::MAX, |kept| {
                format!(
                    "{}\n[... {} bytes truncated ...]\n{}",
                    kept.head, kept.omitted, kept.tail
                )
            });
            let shown = command_stream(&cut);
            assert!(shown.contains("\n[... "), "{at}: {shown:?}");
            assert!(shown.ends_with(" . .the end\n"), "{at}: {shown:?}");
        }
    }

    #[test]
    fn a_files_lines_lose_their_envelope_and_their_tabs_become_four_cells() {
        assert_eq!(
            result(
                "read_file",
                "<path>a.txt</path>\n<content>\n1\talpha\n2\tbeta\n</content>"
            ),
            Detail::Result("1    alpha\n2    beta".into())
        );
        // `tool_result_display.zig:25-29`: anything else is itself.
        assert_eq!(
            result("read_file", "<path>a</path>\n<content>missing close"),
            Detail::Result("<path>a</path>\n<content>missing close".into())
        );
        assert_eq!(
            result("glob_files", "plain output"),
            Detail::Result("plain output".into())
        );
    }

    #[test]
    fn a_result_longer_than_any_tool_returns_keeps_both_ends_and_says_what_the_log_holds() {
        // The screen's bound is the registry's: nothing a tool returned is cut
        // a second time.
        assert_eq!(
            RESULT_BYTES,
            crate::tools::ToolLimits::default().max_output_bytes
        );
        let whole = "\u{e9}".repeat(RESULT_BYTES / 2);
        assert_eq!(result("glob_files", &whole), Detail::Result(whole));
        let long = format!("{}the end", "\u{e9}".repeat(RESULT_BYTES));
        let Detail::Result(kept) = result("glob_files", &long) else {
            panic!("not a result");
        };
        assert!(kept.len() <= RESULT_BYTES, "{}", kept.len());
        let (head, rest) = kept.split_once("\n\u{2026} ").expect("the line");
        let (more, tail) = rest
            .split_once(" more bytes are in the session's log\n")
            .expect("the line's end");
        assert!(long.starts_with(head) && tail.ends_with("\u{e9}the end"));
        assert_eq!(
            head.len() + more.parse::<usize>().unwrap() + tail.len(),
            long.len()
        );
    }

    #[test]
    fn a_detail_is_made_inert_before_it_reaches_a_row() {
        let detail = Detail::Arguments(vec![Argument {
            name: "p\u{1b}[2J".into(),
            value: "v\u{1b}]0;x\u{7}".into(),
            text: true,
        }])
        .made_inert();
        let Detail::Arguments(arguments) = detail else {
            panic!("not arguments");
        };
        // Spelled, not blanked: fx's `\xNN` (`terminalSafeToken`,
        // `text_utils.zig:643-667@481104fd`).
        assert_eq!(arguments[0].name, "p\\x1b[2J");
        assert_eq!(arguments[0].value, "v\\x1b]0;x\\x07");
        // A command's output that never went through `command_stream` (made
        // here by hand) is spelled the same; its line break and tab stay.
        let Detail::Command { output, status } = Detail::Command {
            output: "a\u{1b}[31mb\nc\td\u{202e}".into(),
            status: Some("s\u{7}".into()),
        }
        .made_inert() else {
            panic!("not a command");
        };
        assert_eq!(output, "a\\x1b[31mb\nc\td\\u{202e}");
        assert_eq!(status.as_deref(), Some("s\\x07"));
        // And it is idempotent: what it writes is printable ASCII.
        let again = Detail::Command {
            output: output.clone(),
            status: status.clone(),
        }
        .made_inert();
        assert_eq!(again, Detail::Command { output, status });
    }

    #[test]
    fn a_commands_stream_is_read_as_fxs_decoder_reads_it() {
        // `command_output_content.zig:52-282@481104fd`, one case per branch.
        for (raw, shown) in [
            // Sequences dropped whole: CSI, OSC to BEL and to ST, ESC + Fe.
            ("a\u{1b}[2Jb\u{1b}[31mc", "abc"),
            ("a\u{1b}]0;title\u{7}b\u{1b}]8;;x\u{1b}\\c", "abc"),
            ("a\u{1b}Mb\u{1b}7c", "ab\\x1b7c"),
            // A sequence a control interrupts, or the stream ends inside, is
            // written back, its controls `\xNN`; a line feed inside a CSI is
            // the sequence's, not a line's end.
            ("a\u{1b}[2\u{7}b", "a\\x1b[2\\x07b"),
            ("a\u{1b}[2\nb", "a\\x1b[2\\x0ab"),
            ("a\u{1b}[12", "a\\x1b[12"),
            ("a\u{1b}", "a\\x1b"),
            // `ESC ESC [`: the first written back, the second a sequence.
            ("a\u{1b}\u{1b}[1mb", "a\\x1bb"),
            // Carriage returns: CRLF a line's end, a bare one the line again,
            // the stream's last one dropped.
            ("one\r\ntwo", "one\ntwo"),
            ("over\rX\nnext", "X\nnext"),
            ("a\rb\rc", "c"),
            ("done\r", "done"),
            ("x\r\u{1b}[2Ky", "y"),
            // Tabs and printable ASCII themselves, other controls `\xNN`, C1
            // `\u{00NN}`, the rest itself (the marks are `detail_spelled`'s).
            ("a\tb\u{7}c\u{7f}d", "a\tb\\x07c\\x7fd"),
            ("e\u{9b}f\u{85}", "e\\u{009b}f\\u{0085}"),
            ("\u{202e}\u{e9}", "\u{202e}\u{e9}"),
        ] {
            assert_eq!(command_stream(raw), shown, "{raw:?}");
        }
        // A sequence that runs past what fx keeps of it ends `...`.
        let long = format!("\u{1b}[{}", "1;".repeat(40));
        let kept = command_stream(&long);
        assert!(kept.ends_with("..."), "{kept:?}");
        assert_eq!(
            kept.len(),
            "\\x1b".len() + ESCAPE_KEPT_BYTES - 1 + "...".len()
        );
        // At the 64th byte: `ESC ]` and 61 bytes are 63, `é` would be the 64th
        // and 65th, so it ends what is kept -- and the `b` after it, which
        // would fit, is not kept either, as fx keeps nothing past its 64th
        // byte (`recordEscapeByte`, `:255-262`). fx keeps `é`'s first byte;
        // a character here is kept whole or not at all.
        let osc = format!("\u{1b}]{}\u{e9}b", "a".repeat(61));
        assert_eq!(command_stream(&osc), format!("\\x1b]{}...", "a".repeat(61)));
        // Each stream is its own: stdout's carriage return does not reach
        // into stderr.
        let framed = "<command>x</command>\n<cwd>.</cwd>\n<exit_code>0</exit_code>\n<stdout>\nout\r</stdout>\n<stderr>\nerr\n</stderr>\n";
        assert_eq!(
            result("terminal", framed),
            Detail::Command {
                output: "outerr".into(),
                status: None,
            }
        );
    }

    // -- T-U1-SAFE: what a terminal would act on, in a call's detail rows ----

    /// `p5-transcript-safe`'s step: a command whose own text carries a
    /// right-to-left override, a zero-width space, a byte-order mark, an
    /// `ESC[2J`, the C1 `U+009B`, a tab, the Arabic letter mark, a
    /// right-to-left isolate and -- after a comment -- a trailing carriage
    /// return, printing a file that holds the same and ends its line on CRLF,
    /// then a line a bare carriage return rewrites; then a read of that file.
    /// Each detail as the bridge hands it over (`made_inert`).
    fn unsafe_detail_record() -> FullTranscript {
        let command_text =
            ": 'A\u{202e}B\u{200b}C\u{feff}D\u{1b}[2JE\u{9b}F\tG\u{61c}H\u{2067}I'; cat safe.txt # \r";
        let file = "a\u{202e}b\u{200b}c\u{feff}d\u{1b}[2Je\u{9b}f\tg\u{61c}h\u{2067}i\r\nover\rX\n";
        let mut record = record();
        let detail = |record: &mut FullTranscript, id: &str, detail: Detail| {
            record.observe(&UiEvent::ToolDetail {
                call_id: id.into(),
                detail: detail.made_inert(),
            });
        };
        let input = json!({"action": "exec", "command": command_text});
        record.tool_started("c", &command(command_text));
        detail(
            &mut record,
            "c",
            Detail::Arguments(arguments("terminal", &input)),
        );
        // `crate::tools::terminal`'s frame, as `p5-transcript-safe`'s
        // gateway log has it.
        let framed = format!(
            "<command>x</command>\n<cwd>.</cwd>\n<exit_code>0</exit_code>\n<stdout>\n{file}</stdout>\n<stderr>\n</stderr>\n"
        );
        detail(&mut record, "c", result("terminal", &framed));
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        let input = json!({"path": "safe.txt"});
        record.tool_started("r", &read("safe.txt"));
        detail(
            &mut record,
            "r",
            Detail::Arguments(arguments("read_file", &input)),
        );
        let read = "<path>safe.txt</path>\n<content>\n1\ta\u{202e}b\u{200b}c\u{feff}d\u{1b}[2Je\u{9b}f\tg\u{61c}h\u{2067}i\r\n2\tover\rX\n</content>";
        detail(&mut record, "r", result("read_file", read));
        record.tool_finished("r", &finished(true, "", Outcome::Finished, None));
        record
    }

    /// A character no detail row may hand the terminal as itself: a control
    /// other than the escape (which [`only_colours`] reads), or a mark fx
    /// names (`isNonPrintingCodepoint`, `text_utils.zig:703-708@481104fd`) or
    /// this screen does (`U+061C`).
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
    /// this screen writes.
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
    fn an_argument_row_is_spelled_as_fxs_terminal_safe_writer_spells_it() {
        // `p5-transcript-safe`, fx v0.0.16's Ctrl-O: `appendFullSemanticArguments`
        // writes `name: value` through `TerminalSafeIndentedWriter`
        // (`full_transcript_screen.zig:6681-6695@481104fd`, `:5147-5194`): a tab
        // four spaces, every other control `\xNN` -- the trailing carriage
        // return too -- and the marks `\u{NNNN}` (`terminalSafeToken`,
        // `text_utils.zig:643-667@481104fd`), the isolate among them; the
        // Arabic letter mark, which fx writes as itself, is named too
        // (`ctrl-o-command-marks`).
        let rows = screen(&unsafe_detail_record());
        let row = "    command: : 'A\\u{202e}B\\u{200b}C\\u{feff}D\\x1b[2JE\\u{009b}F    G\\u{061c}H\\u{2067}I'; cat safe.txt # \\x0d";
        assert!(rows.iter().any(|shown| shown == row), "{rows:#?}");
    }

    #[test]
    fn a_read_row_is_spelled_as_fxs_terminal_safe_writer_spells_it() {
        // The same writer for a tool's result (`appendStoredResultContent`,
        // `:5196-5229@481104fd`, and the inline result, `:6856-6864`): each
        // line's carriage return `\x0d`, the bare one too.
        let rows = screen(&unsafe_detail_record());
        for row in [
            "    1    a\\u{202e}b\\u{200b}c\\u{feff}d\\x1b[2Je\\u{009b}f    g\\u{061c}h\\u{2067}i\\x0d",
            "    2    over\\x0dX",
        ] {
            assert!(
                rows.iter().any(|shown| shown == row),
                "{row:?} in {rows:#?}"
            );
        }
    }

    #[test]
    fn a_command_row_is_decoded_as_fxs_command_output_is_and_names_the_marks() {
        // fx's command output goes through its `Decoder`
        // (`command_output_content.zig:52-282@481104fd`) instead: an escape
        // sequence is dropped, a bare carriage return starts the line again,
        // CRLF ends it, the C1 control is `\u{009b}`, and the tab is kept to
        // the next eight-column stop of the screen (`wrapLiteralCommandOutput`,
        // `assistant_wrap.zig:524-546@481104fd`). fx leaves the marks as they
        // are (`:171-173`); here they are named as on every other detail row
        // (`scripts/fxcap/parity-ledger.toml`, `ctrl-o-command-marks`).
        let rows = screen(&unsafe_detail_record());
        let at = rows
            .iter()
            .position(|row| row.starts_with("    a\\u{202e}"))
            .unwrap_or_else(|| panic!("the output's first row in {rows:#?}"));
        assert_eq!(
            rows[at..at + 2],
            [
                "    a\\u{202e}b\\u{200b}c\\u{feff}de\\u{009b}f      g\\u{061c}h\\u{2067}i",
                "    X",
            ]
        );
    }

    #[test]
    fn no_detail_row_hands_the_terminal_a_control_or_a_mark_at_any_width() {
        let record = unsafe_detail_record();
        for cols in [10u16, 24, 80, 120] {
            // Every row the record lays out at this width, not one page of it.
            let (total, _) = record.measure(cols, DARK);
            let rows = record.window(0, total, cols, DARK);
            assert_eq!(rows.len(), total, "{cols}");
            if cols == 10 {
                assert!(total > viewport(40), "{total} rows fit one page");
            }
            for row in &rows {
                assert!(wrap::width(row) <= cols, "{cols}: {row:?}");
            }
            // The detail rows: the grey, then the indent (`indented`,
            // `literal`). Not the calls' own rows: those are CALLROW-SAFE's
            // (`toolgroup`'s `no_calls_row_hands_the_terminal_a_control_or_a_mark_at_any_width`).
            let detail = format!("{}{DETAIL}", DARK.dim());
            let details: Vec<&String> =
                rows.iter().filter(|row| row.starts_with(&detail)).collect();
            assert!(details.len() >= 5, "{cols}: {details:?}");
            for row in details {
                assert!(!row.chars().any(obeyed_or_hidden), "{cols}: {row:?}");
                assert!(only_colours(row), "{cols}: {row:?}");
            }
        }
    }

    #[test]
    fn a_bound_cuts_no_spelling_and_a_row_that_does_leaves_inert_ascii() {
        // Each text is bounded as the log holds it and spelled after, so the
        // bound's cuts fall between its own characters and sequences, and
        // what is on either side of the line it leaves is spelled whole.
        let spelled_whole = |text: &str, spelling: &str| {
            let (head, rest) = text.split_once("\n\u{2026} ").expect("the bound's line");
            let (_, tail) = rest.split_once(" log\n").expect("the line's end");
            for side in [head, tail] {
                assert!(side.len() > 4 * spelling.len());
                assert_eq!(side.replace(spelling, ""), "", "{spelling}");
            }
        };
        let raw = "\u{9b}".repeat(RESULT_BYTES / 2 + 8);
        let framed = format!(
            "<command>x</command>\n<cwd>.</cwd>\n<exit_code>0</exit_code>\n<stdout>\n{raw}</stdout>\n<stderr>\n</stderr>\n"
        );
        let Detail::Command { output, .. } = result("terminal", &framed).made_inert() else {
            panic!("not a command");
        };
        spelled_whole(&output, "\\u{009b}");
        let raw = "\u{1b}[2J".repeat(RESULT_BYTES / 4 + 8);
        let Detail::Result(text) = result("read_file", &raw).made_inert() else {
            panic!("not a result");
        };
        spelled_whole(&text, "\\x1b[2J");
        // And a row can break inside a spelling: each piece is ASCII, and
        // the rows read back to it.
        for (rows, width) in [
            (indented("\\u{202e}", 6, DARK), 6),
            (literal("\\u{202e}", 7, DARK), 7),
        ] {
            let rows = plain(&rows);
            assert!(rows.len() > 1, "{rows:?}");
            let joined: String = rows.iter().map(|row| row.trim_start()).collect();
            assert_eq!(joined, "\\u{202e}", "{rows:?}");
            for row in &rows {
                assert!(wrap::width(row) <= width, "{row:?}");
                assert!(row.chars().all(|c| c.is_ascii_graphic() || c == ' '));
            }
        }
    }

    #[test]
    fn a_detail_row_wraps_under_its_indent_and_never_overruns_the_screen() {
        let rows = indented(&"word ".repeat(30), 40, DARK);
        assert!(rows.len() > 1);
        for row in &rows {
            assert!(row.starts_with("\u{1b}[38;5;245m    word"), "{row:?}");
            assert!(wrap::width(row) <= 40, "{row:?}");
        }
        assert_eq!(
            plain(&indented("a\n\nb", 40, DARK)),
            ["    a", "    ", "    b"]
        );
    }

    #[test]
    fn a_command_lines_tab_loses_no_character_when_its_word_moves_down() {
        // T-U1-SAFE review (gpt6, MUST 1): a tab measured where it stood, then
        // moved down with its word by the reflow (`reflowAtWordBreak`,
        // `assistant_wrap.zig:729-775@481104fd`), must not be drawn wider
        // where it lands and cut a character off the row's end.
        for line in [
            "aaa b\t1234567890123",
            "aaaa bbbbbb\t123456789012",
            "aaaaaaaaaa b\t12345678901234567890",
            "aa b\tc\td 12345678901234567 e\tf",
        ] {
            let sent: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            for cols in 8u16..=48 {
                let rows = plain(&indented(line, cols, DARK));
                let kept: String = rows
                    .iter()
                    .flat_map(|row| row.chars())
                    .filter(|c| !c.is_whitespace())
                    .collect();
                assert_eq!(kept, sent, "{line:?} at {cols}: {rows:#?}");
                for row in &rows {
                    assert!(wrap::width(row) <= cols, "{line:?} at {cols}: {row:?}");
                }
            }
        }
        // The review's case: the tab goes to the stop after where it lands
        // (`p5-transcript-safetab`).
        assert_eq!(
            plain(&indented("aaa b\t123456789012", 20, DARK)),
            ["    aaa", "    b   123456789012"]
        );
    }

    /// A journal that keeps what it is told.
    #[derive(Default)]
    struct Kept(Vec<SessionEvent>, Vec<ModelCall>);
    impl TurnJournal for Kept {
        fn record(&mut self, event: SessionEvent) {
            self.0.push(event);
        }

        fn change_made(&mut self, _call_id: &str, _change: &crate::permission::ApprovalDiff) {}

        fn presented(&mut self, _call_id: &str, _tool: &str, _text: &str) {}

        fn called(&mut self, call: &ModelCall) {
            self.1.push(call.clone());
        }

        fn attach_images(&mut self, _images: &[crate::image::Image]) -> Option<std::path::PathBuf> {
            None
        }

        fn attach_tool_images(&mut self, _call_id: &str, _images: &[crate::image::ToolImage]) {}

        fn state(&self) -> Option<&crate::session::DurableState> {
            None
        }
    }

    #[test]
    fn the_journal_tee_records_first_and_hands_over_what_the_document_never_gets() {
        let (events, mut received) = tokio::sync::mpsc::channel(8);
        let mut kept = Kept::default();
        {
            let mut teed = Teed::new(&mut kept, "gateway", events, CancellationToken::new());
            teed.record(SessionEvent::UserMessage { text: "hi".into() });
            teed.record(SessionEvent::AssistantMessage {
                text: String::new(),
                tool_calls: vec![crate::session::RecordedToolCall {
                    id: "c".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a\tb"}),
                }],
                raw_content: Vec::new(),
                responses_state: Vec::new(),
                wire: None,
                model: None,
            });
            teed.record(SessionEvent::ToolResult {
                ending: None,
                lines: None,
                change: None,
                call_id: "c".into(),
                tool: "read_file".into(),
                ok: true,
                output: "<path>a</path>\n<content>\n1\tx\n</content>".into(),
            });
        }
        assert_eq!(kept.0.len(), 3, "a record was not journalled");
        let opened = received.try_recv().expect("that the log has the prompt");
        assert_eq!(opened, UiEvent::Recorded);
        assert_eq!(
            received.try_recv().expect("the arguments"),
            UiEvent::ToolDetail {
                call_id: "c".into(),
                detail: Detail::Arguments(vec![Argument {
                    name: "path".into(),
                    value: "a    b".into(),
                    // The heading spells the tab `\x09`, so it never shows the
                    // value as written.
                    text: false,
                }]),
            }
        );
        assert_eq!(
            received.try_recv().expect("the result"),
            UiEvent::ToolDetail {
                call_id: "c".into(),
                detail: Detail::Result("1    x".into()),
            }
        );
        assert!(
            received.try_recv().is_err(),
            "a user message is not a detail"
        );

        // A change goes to the screen alone: the log keeps no diff.
        let (events, mut received) = tokio::sync::mpsc::channel(8);
        let mut kept = Kept::default();
        Teed::new(&mut kept, "gateway", events, CancellationToken::new())
            .change_made("w", &ApprovalDiff::of("old\n", "new\u{1b}[2J\n"));
        assert!(kept.0.is_empty(), "a change was journalled");
        assert_eq!(
            received.try_recv().expect("the change"),
            UiEvent::ToolDetail {
                call_id: "w".into(),
                detail: Detail::Change(ApprovalDiff::of("old\n", "new\u{1b}[2J\n")).made_inert(),
            }
        );

        // A stopped command's account goes to the screen alone, read as a
        // command's: what it wrote and the signal it died of
        // (`fx-resume-tools-40x120-live-ctrl-o`).
        let (events, mut received) = tokio::sync::mpsc::channel(8);
        let mut kept = Kept::default();
        Teed::new(&mut kept, "gateway", events, CancellationToken::new()).presented(
            "t",
            "terminal",
            "<command>sleep 4</command>\n<cwd>.</cwd>\n<signal>15</signal>\n<stdout>\nstarted\n</stdout>\n<stderr>\n</stderr>\n",
        );
        assert!(kept.0.is_empty(), "the screen's account was journalled");
        assert_eq!(
            received.try_recv().expect("the account"),
            UiEvent::ToolDetail {
                call_id: "t".into(),
                detail: Detail::Command {
                    output: "started".into(),
                    status: Some("signal 15".into()),
                },
            }
        );

        // And one killed at its deadline: what it wrote, then `timed out`
        // (`fx-timeout-40x120-live-ctrl-o`).
        assert_eq!(
            result(
                "terminal",
                "<command>x</command>\n<cwd>.</cwd>\n<timed_out/>\n<stdout>\nstarted\n</stdout>\n<stderr>\n</stderr>\n",
            ),
            Detail::Command {
                output: "started".into(),
                status: Some("timed out".into()),
            }
        );

        // A cancelled turn still journals everything and hands nothing over.
        let (events, mut received) = tokio::sync::mpsc::channel(8);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut kept = Kept::default();
        Teed::new(&mut kept, "gateway", events, cancel).record(SessionEvent::ToolResult {
            ending: None,
            lines: None,
            change: None,
            call_id: "c".into(),
            tool: "glob_files".into(),
            ok: true,
            output: "x".into(),
        });
        assert_eq!(kept.0.len(), 1);
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn the_tee_shows_a_settled_call_with_its_provider_and_a_stopped_turns_too() {
        // The log keeps no provider of the call's own (`ModelCall::provider`):
        // the document is told the one the turn asked. A stopped turn's token
        // refuses every other event, and the call it stopped still gets its
        // line.
        for (end, stopped) in [(answered(None), false), (CallEnd::Stopped, true)] {
            let (events, mut received) = tokio::sync::mpsc::channel(8);
            let cancel = CancellationToken::new();
            if stopped {
                cancel.cancel();
            }
            let mut kept = Kept::default();
            let made = ModelCall {
                provider: String::new(),
                ..call(end.clone())
            };
            Teed::new(&mut kept, "llmux", events, cancel).called(&made);
            assert_eq!(kept.1, std::slice::from_ref(&made));
            assert_eq!(
                received.try_recv().expect("the call"),
                UiEvent::Called(ModelCall {
                    provider: "llmux".to_string(),
                    ..made
                })
            );
        }
    }

    #[test]
    fn every_row_fits_the_screen_at_every_width() {
        let mut record = record();
        record.welcome();
        record.prompt(&"long prompt ".repeat(20));
        record.answer(&format!(
            "{}\n\n```rust\nfn main() {{}}\n```\n",
            "prose ".repeat(40)
        ));
        record.tool_started("c", &command(&"x".repeat(300)));
        record.observe(&UiEvent::ToolDetail {
            call_id: "c".into(),
            detail: Detail::Command {
                output: "y".repeat(300),
                status: Some("exit code 1".into()),
            },
        });
        record.tool_finished("c", &finished(true, "", Outcome::Exited(1), None));
        record.notice(&Notice::error("system", "z".repeat(200)));
        record.open();
        for cols in [10u16, 24, 80, 120] {
            for row in record.rows(cols, 24, DARK, None) {
                assert!(wrap::width(&row) <= cols, "{cols}: {row:?}");
            }
        }
    }

    // -- v0.0.16: tool rows wrap (427d481f, 6f071dea, 78424464) -------------

    /// The whole screen with no colour, `cols` wide and 40 rows high.
    fn screen_at(record: &FullTranscript, cols: u16) -> Vec<String> {
        plain(&record.rows(cols, 40, DARK, None))
    }

    /// The record's rows on that screen, without the footer under them (whose
    /// own text is cut with an ellipsis on a narrow screen).
    fn record_at(record: &FullTranscript, cols: u16) -> Vec<String> {
        let mut rows = screen_at(record, cols);
        rows.truncate(viewport(40));
        rows
    }

    fn with_arguments(record: &mut FullTranscript, id: &str, tool: &str, input: &Value) {
        record.observe(&UiEvent::ToolDetail {
            call_id: id.into(),
            detail: Detail::Arguments(arguments(tool, input)),
        });
    }

    #[test]
    fn a_long_heading_wraps_instead_of_being_cut() {
        // `full projection wraps a long tool status instead of clipping it`
        // (`full_transcript_screen.zig:969-995@481104fd`).
        let mut record = record();
        record.tool_started(
            "c",
            &command("printf a deliberately long query that reaches FULL_STATUS_TAIL"),
        );
        let rows = record_at(&record, 24);
        let at = rows
            .iter()
            .position(|row| row.starts_with("\u{25cf} Running printf a"))
            .expect("the heading");
        assert!(rows[at + 1].starts_with("  "), "{rows:?}");
        assert!(rows.concat().contains("FULL_STATUS_TAIL"), "{rows:?}");
        assert!(!rows.concat().contains('\u{2026}'), "{rows:?}");
        for row in record.rows(24, 40, DARK, None) {
            assert!(wrap::width(&row) <= 24, "{row:?}");
        }
    }

    #[test]
    fn a_heading_is_cut_only_where_fxs_own_bound_on_its_phrase_cuts_it() {
        // T-U1+U2's review found the heading cut at 1 KB where fx shows it
        // whole: fx never clips an expanded row (`formatExpandedChild`,
        // `tool_group_projection.zig:786-787@481104fd`) and bounds only the
        // phrase it is made of -- a command at 14 399 bytes
        // (`formatRunCommandDetailBounded`, `src/core/tooling/
        // tool_presentation.zig:432-447`, with `max_run_command_reflow_bytes`,
        // `:22`), a file change's path at 4 096 (`fileMutationDisplayPath`,
        // `src/core/agent/runtime/tool_presentation.zig:736-753`,
        // `diff.max_encoded_label_bytes`), each cut back to leave room for
        // `...` (`encodeTerminalSafe`). Every other argument fx writes raw at
        // any length (`formatToolAction`, `src/core/app/app_agent_runtime.zig:
        // 1248-1310`; `presentationLabelValue`, `src/core/tooling/
        // tool_dispatch.zig:626-647`): xfx spells it (ledger
        // `call-row-raw-argument`) and shows it whole too.
        let heading = |shown: Shown| -> String {
            let mut record = record();
            record.tool_started("c", &shown);
            record.tool_finished("c", &finished(true, "", Outcome::Finished, None));
            let rows = plain(&record.rows(120, 20_000, DARK, None));
            let at = rows
                .iter()
                .position(|row| row.starts_with('\u{25cf}'))
                .expect("the heading");
            let mut whole = rows[at].clone();
            for row in &rows[at + 1..] {
                if row == TIME {
                    break;
                }
                whole.push_str(row.strip_prefix(DETAIL).expect("a continuation"));
            }
            whole
        };
        let write = |path: &str| {
            crate::tools::mutate::WRITE_FILE.shown(&json!({"path": path, "content": "x"}))
        };
        let a = |count: usize| "a".repeat(count);
        for (shown, expected) in [
            (command(&a(14_399)), format!("\u{25cf} Ran {}", a(14_399))),
            (
                command(&a(14_400)),
                format!("\u{25cf} Ran {}...", a(14_396)),
            ),
            (write(&a(4_096)), format!("\u{25cf} Wrote {}", a(4_096))),
            (write(&a(4_097)), format!("\u{25cf} Wrote {}...", a(4_093))),
            (
                crate::tools::mutate::EDIT_FILE
                    .shown(&json!({"path": a(4_097), "old_string": "x", "new_string": "y"})),
                format!("\u{25cf} Edited {}...", a(4_093)),
            ),
            // Past the old 1 KB cut and past a file change's bound: whole, as
            // on fx -- a read's path, a pattern, a listed directory, a new folder's path.
            (read(&a(3_000)), format!("\u{25cf} Read {}", a(3_000))),
            (read(&a(20_000)), format!("\u{25cf} Read {}", a(20_000))),
            (
                read::GLOB_FILES.shown(&json!({"pattern": a(20_000)})),
                format!("\u{25cf} Matched {}", a(20_000)),
            ),
            (
                read::LIST_FILES.shown(&json!({"path": a(20_000)})),
                format!("\u{25cf} Listed {}", a(20_000)),
            ),
            (
                crate::tools::mutate::CREATE_FOLDER.shown(&json!({"path": a(20_000)})),
                format!("\u{25cf} Created {}", a(20_000)),
            ),
        ] {
            let got = heading(shown);
            assert!(
                got == expected,
                "{} bytes, ends {:?}, wanted {} ending {:?}",
                got.len(),
                &got[got.len().saturating_sub(12)..],
                expected.len(),
                &expected[expected.len() - 12..]
            );
        }
    }

    #[test]
    fn a_groups_calls_wrap_past_their_mark_and_keep_the_commands_colours() {
        // `expanded rows wrap under their tree rail and keep command styling`
        // (`tool_group_projection.zig:2053-2131@481104fd`), at 24 columns.
        let first = "printf 'alpha beta gamma delta epsilon zeta eta theta'";
        let last = "printf 'iota kappa lambda mu nu xi omicron pi rho'";
        let mut record = record();
        for (id, text) in [("c1", first), ("c2", last)] {
            record.tool_started(id, &command(text));
            record.tool_finished(id, &finished(true, "", Outcome::Exited(0), None));
        }
        let painted = record.rows(24, 40, DARK, None);
        let rows = record_at(&record, 24);
        assert!(!rows.concat().contains('\u{2026}'));
        let first_child = rows
            .iter()
            .position(|row| row.starts_with('\u{25cf}'))
            .expect("the first call");
        let last_child = rows
            .iter()
            .rposition(|row| row.starts_with('\u{25cf}'))
            .expect("the last call");
        assert!(last_child > first_child + 1, "{rows:?}");

        let geometry = super::super::layout::solve(40, 120, 1).expect("a band");
        let mut grid = super::super::grid::Grid::blank(40, 24);
        for (index, row) in painted.iter().enumerate() {
            grid.place_row(u16::try_from(index + 1).expect("line"), row, &geometry);
        }
        let colour =
            |line: usize, column: u16| match grid.cell(u16::try_from(line + 1).unwrap(), column) {
                Some(super::super::grid::Cell::Lead { sgr, .. }) => sgr.color().expect("a colour"),
                other => panic!("row {line}, column {column}: {other:?}"),
            };
        let last_content = |line: usize| colour(line, wrap::width(&rows[line]));
        // Each call is an entry of its own: the first call's line ends at the
        // time under it.
        let first_end = first_child
            + rows[first_child..]
                .iter()
                .position(|row| row == TIME)
                .expect("the time under the first call");
        assert!(first_end > first_child + 1, "{rows:?}");
        // Each continues past its mark, unstyled there, and its quoted
        // argument keeps the string's colour across every wrap.
        for (line, row) in rows
            .iter()
            .enumerate()
            .take(first_end)
            .skip(first_child + 1)
        {
            assert!(row.starts_with(DETAIL), "{row:?}");
            let before = last_content(line - 1);
            assert_ne!(before, super::super::check::Color::Default, "row {line}");
            assert_eq!(colour(line, 5), before, "row {line}");
        }
        let end = rows[last_child..]
            .iter()
            .position(|row| row == TIME)
            .map_or(rows.len(), |time| last_child + time);
        assert!(end > last_child + 1, "{rows:?}");
        for row in &rows[last_child + 1..end] {
            assert!(
                row.starts_with(DETAIL) && !row.starts_with("     "),
                "{row:?}"
            );
        }
        // Nothing is hidden: each call's rows hold its whole command.
        let joined = |from: usize, to: usize| -> String {
            rows[from..to]
                .iter()
                .map(|row| row.trim_start_matches(['\u{25cf}', ' ']))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(joined(first_child, first_end), format!("Ran {first}"));
        assert_eq!(joined(last_child, end), format!("Ran {last}"));
    }

    #[test]
    fn an_argument_the_line_shows_has_no_row_however_many_rows_the_line_takes() {
        // `argumentVisibleInToolHeading` (`full_transcript_screen.zig@v0.0.21`):
        // the line is wrapped and not cut, so what it says is on the screen at
        // every width; what it does not say keeps its row at every width.
        let text = "printf a deliberately long command with FULL_ARGUMENT_TAIL";
        let input = json!({"action": "exec", "command": text, "profile": "clean"});
        let mut record = record();
        with_arguments(&mut record, "c", "terminal", &input);
        record.tool_started("c", &command(text));
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        for cols in [24, 120] {
            let rows = record_at(&record, cols).concat();
            assert!(rows.contains("FULL_ARGUMENT_TAIL"), "{rows}");
            assert!(!rows.contains('\u{2026}'), "{rows}");
            assert!(!rows.contains("command:"), "{rows}");
            assert!(!rows.contains("action: exec"), "{rows}");
            assert!(rows.contains("profile: clean"), "{rows}");
        }
    }

    #[test]
    fn a_short_argument_a_long_heading_contains_by_chance_keeps_its_row() {
        // `full projection keeps short session input that a long heading
        // contains by chance` (`full_transcript_screen.zig:1089-1128@481104fd`,
        // a terminal session's `chars: y` inside `python3`). xfx's terminal
        // has no sessions; the rule is the same for any short text value.
        let launch = "cd . && python3 - <<'PYEOF' import pathlib led = pathlib.Path(\"docs/workflows/ledger.md\"); s = led.read_text() old = \"Fixed in draft\" assert old in s";
        let input = json!({"action": "exec", "command": launch, "chars": "y"});
        let mut record = record();
        with_arguments(&mut record, "c", "terminal", &input);
        record.tool_started("c", &command(launch));
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        let rows = screen_at(&record, 80).concat();
        assert!(rows.contains("Ran cd . && python3"), "{rows}");
        assert!(rows.contains("chars: y"), "{rows}");
        // Blanks at the end of a line are on no screen, so a value that ends
        // on some keeps its row (`fx-read-failures-40x120-ctrl-o`).
        let input = json!({"path": "  a.txt  "});
        let mut record = self::record();
        with_arguments(&mut record, "r", "read_file", &input);
        record.tool_started("r", &read("  a.txt  "));
        record.tool_finished("r", &finished(true, "", Outcome::Finished, None));
        assert_eq!(screen_at(&record, 80)[1].trim_end(), "    path:   a.txt");
        // The rule's other half: an empty value is never "shown already".
        let input = json!({"action": "exec", "command": "ls", "note": ""});
        let mut record = self::record();
        with_arguments(&mut record, "c", "terminal", &input);
        record.tool_started("c", &command("ls"));
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        assert!(
            screen_at(&record, 80).iter().any(|row| row == "    note:"),
            "{:?}",
            screen_at(&record, 80)
        );
    }

    #[test]
    fn tool_rows_fit_the_narrowest_screens() {
        // A prefix wider than the room is left off, and a wide character a
        // row cannot hold is a `?` (`transcript_blocks.zig:922-923,941@481104fd`).
        let mut record = record();
        record.tool_started("c", &command("echo \u{65e5}\u{672c} wide words"));
        record.tool_started("d", &command("ls"));
        for cols in 1u16..=6 {
            let rows = record.rows(cols, 40, DARK, None);
            for row in &rows {
                assert!(wrap::width(row) <= cols, "{cols}: {row:?}");
            }
        }
        assert!(screen_at(&record, 1).concat().contains('?'));
    }

    // -- v0.0.16: the reading position holds (026a8f4e, b1a53b01) ----------

    /// `p5-transcript-anchormid`'s record: the session's, a prompt, five reads
    /// of twelve lines each and a command whose `Running` heading is wider
    /// than 120 columns and whose `Ran` one is not.
    fn reading_session(prompt: &str) -> FullTranscript {
        let mut record = record();
        record.welcome();
        record.full_detail(Notice::neutral(
            "session",
            "provider: gateway \u{b7} model: fake/model-a\nmcp: none",
        ));
        record.prompt(prompt);
        for name in ["a", "b", "c", "d", "e"] {
            let id = format!("r{name}");
            record.tool_started(&id, &read(&format!("{name}.txt")));
            let lines: String = (1..=12)
                .map(|n| format!("{name} line {n} of the {name} file\n"))
                .collect();
            record.observe(&UiEvent::ToolDetail {
                call_id: id.clone(),
                detail: Detail::Result(lines),
            });
            record.tool_finished(&id, &finished(true, "", Outcome::Finished, None));
        }
        let words: Vec<String> = (0..24).map(|n| format!("w{n:02}")).collect();
        let long = format!("sleep 9; echo  {} zz", words.join(" "));
        with_arguments(
            &mut record,
            "c",
            "terminal",
            &json!({"action": "exec", "command": long}),
        );
        record.tool_started("c", &command(&long));
        record
    }

    /// What arrives while the reader is a page up: the command settles (its
    /// heading loses a row), and the answer and its request's line land below.
    fn settle_under(record: &mut FullTranscript) {
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        record.answer("Done reading.");
        record.called(call(answered(None)));
        record.turn_over();
    }

    #[test]
    fn the_reading_position_holds_when_the_page_rebuilds_above_and_below_it() {
        // fx v0.0.16 `p5-transcript-anchormid` `full-pgup` and
        // `full-pgup-after`: row 1 is `a line 9 of the a file` in both; c1db919 jumped five rows to `a line 3`.
        let mut record = reading_session("read and wait");
        record.open();
        let tail = screen(&record);
        assert_eq!(record.key(Action::PageUp, 120, 40, DARK), Reply::Moved);
        let before = screen(&record);
        settle_under(&mut record);
        let after = screen(&record);
        // The hold first, so that a build without the wrap (one whose
        // heading never changes height) is held to it too.
        assert_eq!(after[..38], before[..38]);
        // And it still moves from where it is.
        assert_eq!(record.key(Action::Down, 120, 40, DARK), Reply::Moved);
        assert_eq!(screen(&record)[0], before[3]);
        // What the rebuild changed below the view: the `Running` heading,
        // two rows wrapped, is a `Ran` one of one row.
        let heading = tail
            .iter()
            .position(|row| row.starts_with("\u{25cf} Running sleep 9;"))
            .expect("the heading");
        assert_eq!(tail[heading + 1], "    zz", "the heading wraps to two rows");
    }

    #[test]
    fn a_reader_in_an_entry_stays_in_it_when_one_is_put_in_above_or_taken_out() {
        // A page names its entries by an id that stays theirs, not by their
        // places: a request's line goes in above the calls its reply wrote,
        // and half an answer is taken back from above what came after it.
        let mut record = record();
        tall_first_turn(&mut record, 60);
        record.answer("half an answer\n");
        record.called(call(failed(Some(2))));
        record.tool_written("a", &read("a.txt"));
        for index in 0..60 {
            record.tool_written(&format!("w{index}"), &read("w.txt"));
        }
        record.open();
        let reading = |record: &FullTranscript| {
            record
                .all_rows(120, DARK)
                .iter()
                .position(|row| row.contains("Preparing to read a.txt"))
                .expect("the call")
        };
        let view = record.view.as_ref().expect("open");
        view.reading.set(Reading {
            scroll_rows: reading(&record),
            follow_tail: false,
            ..Reading::default()
        });
        let before = page_now(&record);
        assert!(
            before[0].ends_with("Preparing to read a.txt"),
            "{before:#?}"
        );
        record.called(call(answered(Some(2))));
        assert_eq!(page_now(&record), before, "a line went in above");
        let half = record
            .entries
            .iter()
            .position(|entry| matches!(entry.body, Body::Called(_)))
            .expect("the failed request");
        record.remove(half - 1..half);
        assert_eq!(page_now(&record), before, "the half went out above");
    }

    #[test]
    fn a_reader_near_the_top_keeps_the_row_when_the_width_changes() {
        // `p5-transcript-records`: a row near the top, at 80 columns and back.
        let mut record = reading_session("read and wait");
        settle_under(&mut record);
        record.open();
        while record.key(Action::PageUp, 120, 40, DARK) == Reply::Moved {}
        assert_eq!(record.key(Action::Down, 120, 40, DARK), Reply::Moved);
        let wide = screen(&record);
        assert!(wide[0].contains("mcp: none"), "{wide:?}");
        let narrow = screen_at(&record, 80);
        assert!(narrow[0].contains("mcp: none"), "{narrow:?}");
        assert_eq!(screen(&record)[0], wide[0]);
    }

    /// A record taller than the screen: a first turn of `lines` list rows.
    fn tall_first_turn(record: &mut FullTranscript, lines: usize) {
        record.prompt("first");
        record.answer(
            &(1..=lines)
                .map(|n| format!("- filler {n}\n"))
                .collect::<String>(),
        );
        record.usage("  0s (\u{2191}1 \u{2193}2)");
    }

    /// The page the screen shows now: its first 38 rows at 40x120.
    fn page_now(record: &FullTranscript) -> Vec<String> {
        screen(record)[..38].to_vec()
    }

    #[test]
    fn a_reader_near_an_entry_that_lays_out_as_nothing_holds_when_it_becomes_visible() {
        // fx's rule for a page that rebuilds: the reader is pinned to the
        // marked entry the old page shows at its offset, and how far into it
        // (`pin_reading_position`, `transcript_presentation.zig:144-164`), and
        // found there again on the new page (`select_visual_offset`,
        // `:166-202`); a bookmark whose entry has no mark takes the nearest
        // marked entry before it, else the one after (`resolve_bookmark_row`,
        // `:278-298@481104fd`; `position.rs`). An entry that lays out as
        // nothing has no mark (`measure`), so the entry above it holds the
        // reader, and nothing moves when the entry fills in below.
        let code: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        let block = |record: &FullTranscript| {
            plain(&record.all_rows(120, DARK))
                .iter()
                .position(|row| row.starts_with("  \u{2500} sh "))
                .expect("the block's top")
        };

        // 1. A reader on the blank row under a block, a running write (no
        //    row yet) between the block and the summary; the write finishes.
        let mut record = record();
        record.prompt("go");
        record.answer(&format!("Lead line.\n\n```sh\n{code}```\n"));
        let input = json!({"path": "a.txt", "content": "x"});
        record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
        record.usage("  0s (\u{2191}1 \u{2193}2)");
        tall_first_turn(&mut record, 60);
        record.open();
        let top = block(&record);
        let under = top + 52;
        let view = record.view.as_ref().expect("open");
        view.reading.set(Reading {
            scroll_rows: under,
            follow_tail: false,
            ..Reading::default()
        });
        let before = page_now(&record);
        assert_eq!(before[0], "", "{before:#?}");
        assert!(before[1].starts_with("  Turn"), "{before:#?}");
        record.tool_finished("w", &finished(true, "", Outcome::Finished, None));
        let after = page_now(&record);
        let rows = plain(&record.all_rows(120, DARK));
        assert_eq!(after, rows[under..under + 38], "{after:#?}");
        assert_eq!(after[0], "", "{after:#?}");
        assert!(after[1].ends_with("Wrote a.txt"), "{after:#?}");
        assert!(
            !record
                .view
                .as_ref()
                .expect("open")
                .reading
                .get()
                .follow_tail
        );

        // 2. A reader pinned on a whitespace-only run under a tall block,
        //    its bookmark naming the run: it has no mark, so the block above
        //    holds the reader, a row into it; prose then joins the run.
        let mut record = self::record();
        tall_first_turn(&mut record, 10);
        record.prompt("go");
        record.answer(&format!("Lead line.\n\n```sh\n{code}```\n\n"));
        let last = record.entries.last().expect("an entry");
        let run = last.id;
        assert!(
            matches!(&last.body, Body::Response(events)
                if events.iter().all(|event| matches!(event, markdown::Event::Text(text) if text.trim().is_empty()))),
            "the answer's last entry is a run of line breaks"
        );
        record.open();
        let top = block(&record);
        let view = record.view.as_ref().expect("open");
        view.reading.set(Reading {
            scroll_rows: 0,
            follow_tail: false,
            bookmark: Some(run),
            bookmark_intra_row: 1,
            bookmark_pending: true,
        });
        let before = page_now(&record);
        let rows = plain(&record.all_rows(120, DARK));
        assert_eq!(before, rows[top + 1..top + 39], "{before:#?}");
        assert_eq!(before[0], "  line 1");
        record.answer("Then text.\n");
        let after = page_now(&record);
        let rows = plain(&record.all_rows(120, DARK));
        assert!(rows.iter().any(|row| row == "  Then text."), "{rows:#?}");
        assert_eq!(after, rows[top + 1..top + 39], "{after:#?}");
        assert!(
            !record
                .view
                .as_ref()
                .expect("open")
                .reading
                .get()
                .follow_tail
        );

        // 3. The same with nothing marked before the run's place: a running
        //    write is the record's first entry, so a bookmark naming it takes
        //    the entry after it, the prompt; the write finishes above it.
        let mut record = self::record();
        record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
        tall_first_turn(&mut record, 60);
        record.open();
        let view = record.view.as_ref().expect("open");
        view.reading.set(Reading {
            scroll_rows: 5,
            follow_tail: false,
            bookmark: Some(record.entries[0].id),
            bookmark_intra_row: 0,
            bookmark_pending: true,
        });
        let before = page_now(&record);
        assert_eq!(before[0], "\u{2503} first", "{before:#?}");
        record.tool_finished("w", &finished(true, "", Outcome::Finished, None));
        let after = page_now(&record);
        let rows = plain(&record.all_rows(120, DARK));
        let prompt = rows
            .iter()
            .position(|row| row == "\u{2503} first")
            .expect("the prompt");
        assert!(prompt > 0, "the write's rows stand above it now: {rows:#?}");
        assert_eq!(after, rows[prompt..prompt + 38], "{after:#?}");
    }

    #[test]
    fn a_reader_at_the_tail_follows_an_entry_that_lays_out_as_nothing_when_it_becomes_visible() {
        // At the tail the screen follows it (`select_visual_offset`,
        // `transcript_presentation.zig:166-202@481104fd`): the rows an empty
        // entry gains at the end are on the screen.
        let tail = |record: &FullTranscript| {
            let rows = plain(&record.all_rows(120, DARK));
            rows[rows.len() - 38..].to_vec()
        };
        // A whitespace-only run after a block gets its prose.
        let mut record = record();
        tall_first_turn(&mut record, 60);
        record.prompt("go");
        record.answer("Lead line.\n\n```sh\necho end\n```\n\n");
        record.open();
        let before = page_now(&record);
        assert_eq!(before, tail(&record));
        assert_eq!(
            before[37],
            format!("  {}", "\u{2500}".repeat(8)),
            "{before:#?}"
        );
        record.answer("Then text.\n");
        let after = page_now(&record);
        assert_eq!(after, tail(&record));
        assert_eq!(after[37], "  Then text.", "{after:#?}");
        assert_eq!(after[36], "", "{after:#?}");
        assert!(
            record
                .view
                .as_ref()
                .expect("open")
                .reading
                .get()
                .follow_tail
        );
        // A running write at the end finishes.
        let mut record = self::record();
        tall_first_turn(&mut record, 60);
        record.prompt("go");
        let input = json!({"path": "a.txt", "content": "x"});
        record.tool_started("w", &crate::tools::mutate::WRITE_FILE.shown(&input));
        record.open();
        let before = page_now(&record);
        assert_eq!(before, tail(&record));
        assert_eq!(before[36], "\u{2503} go", "{before:#?}");
        record.tool_finished("w", &finished(true, "", Outcome::Finished, None));
        let after = page_now(&record);
        assert_eq!(after, tail(&record));
        assert_ne!(after, before);
        assert!(
            after.iter().any(|row| row.ends_with("Wrote a.txt")),
            "{after:#?}"
        );
        assert!(
            record
                .view
                .as_ref()
                .expect("open")
                .reading
                .get()
                .follow_tail
        );
    }

    #[test]
    fn a_width_change_keeps_the_entry_the_reader_was_in() {
        // A width change is a rebuild: the position is pinned on the page
        // laid out at the old width and found on the new one
        // (`presentationForRebuiltPage`, `transcript/runtime.zig:
        // 11584-11590@481104fd`). At 80 columns the prompt above the view
        // takes another row and the answer below it two more; the reader
        // stays in the same line of the same read.
        let mut record = reading_session(&"read and wait ".repeat(14));
        record.answer(&"tail words ".repeat(30));
        record.open();
        record.key(Action::PageUp, 120, 40, DARK);
        let wide = screen(&record);
        let narrow = screen_at(&record, 80);
        assert_eq!(narrow[0], wide[0]);
        assert_eq!(screen(&record)[..38], wide[..38]);
        // At the tail, a width change keeps the tail.
        while record.key(Action::PageDown, 120, 40, DARK) == Reply::Moved {}
        let narrow = screen_at(&record, 80);
        assert!(narrow[37].trim_end().ends_with("tail words"), "{narrow:?}");
    }

    // -- CALLROW-SAFE: a call's own row, this screen's heading --------------

    /// `p5-call-row-safe`'s step: a command, a glob pattern and a read path,
    /// each with a right-to-left override, a left-to-right isolate, the
    /// Arabic letter mark, `ESC[2J`, a bare carriage return, a tab and the C1
    /// `U+009B`, and each call's arguments as the bridge hands them over. The
    /// read fails; its reason quotes the path.
    fn unsafe_heading_record() -> FullTranscript {
        let command_text =
            "printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\u{1b}[2JE\rF\tG\u{9b}H' >/dev/null";
        let pattern = "n\u{202e}o\u{2066}p\u{061c}q\u{1b}7r\ts\u{9b}t\ru*.md";
        let path = "m\u{202e}n\u{2066}o\u{061c}p\u{1b}[2Jq\tr\u{9b}s\rt.txt";
        let mut record = record();
        let calls = [
            (
                "c",
                "terminal",
                json!({"action": "exec", "command": command_text}),
                command(command_text),
            ),
            (
                "g",
                "glob_files",
                json!({ "pattern": pattern }),
                read::GLOB_FILES.shown(&json!({ "pattern": pattern })),
            ),
            ("r", "read_file", json!({ "path": path }), read(path)),
        ];
        for (id, tool, input, shown) in &calls {
            record.tool_started(id, shown);
            record.observe(&UiEvent::ToolDetail {
                call_id: (*id).into(),
                detail: Detail::Arguments(arguments(tool, input)).made_inert(),
            });
        }
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        record.tool_finished("g", &finished(true, "", Outcome::Finished, None));
        let reason = format!("Path not found: {path}");
        record.tool_finished("r", &finished(false, &reason, Outcome::Finished, None));
        record
    }

    #[test]
    fn a_calls_heading_is_spelled_as_its_transcript_row_is_at_any_width() {
        // fx's heading here is the status phrase its transcript row is made
        // from (`formatExpandedChild`, `tool_group_projection.zig:788-820
        // @481104fd`), wrapped and never cut: the command as
        // `encodeTerminalSafe` wrote it (`p5-call-row-safe-…-full`). The
        // pattern and the path are spelled the same way here, where fx's
        // are raw (ledger `call-row-raw-argument`); so is the Arabic letter
        // mark. The argument rows stay: fx finds none of the three raw values
        // in its heading (`argumentVisibleInToolHeading`).
        let record = unsafe_heading_record();
        for cols in [10u16, 24, 80, 120] {
            for row in record.rows(cols, 400, DARK, None) {
                assert!(wrap::width(&row) <= cols, "{cols}: {row:?}");
                assert!(!row.chars().any(obeyed_or_hidden), "{cols}: {row:?}");
                assert!(only_colours(&row), "{cols}: {row:?}");
            }
        }
        let rows = plain(&record.rows(240, 400, DARK, None));
        for row in [
            r"● Ran printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\x1b[2JE F\x09G\u{009b}H' >/dev/null",
            r"    command: printf '%s' 'A\u{202e}B\u{2066}C\u{061c}D\x1b[2JE\x0dF    G\u{009b}H' >/dev/null",
            r"● Matched n\u{202e}o\u{2066}p\u{061c}q\x1b7r\x09s\u{009b}t\x0du*.md",
            r"    pattern: n\u{202e}o\u{2066}p\u{061c}q\x1b7r    s\u{009b}t\x0du*.md",
            r"● Couldn't read m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq\x09r\u{009b}s\x0dt.txt: Path not found: m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq r\u{009b}s t.txt",
            r"    path: m\u{202e}n\u{2066}o\u{061c}p\x1b[2Jq    r\u{009b}s\x0dt.txt",
        ] {
            assert!(rows.iter().any(|shown| shown == row), "{row}\n{rows:#?}");
        }
    }

    #[test]
    fn a_value_the_heading_had_to_spell_is_never_shown_by_it_already() {
        // `argumentVisibleInToolHeading` (`full_transcript_screen.zig:
        // 6594-6619@481104fd`) looks for the value as the model wrote it in
        // the heading fx spelled: one that holds anything `encodeTerminalSafe`
        // names -- a mark with no control beside it, here -- is never found,
        // and keeps its row. The heading is spelled here too, so the value is
        // judged as it was written, not as this screen spells it
        // (`Argument::text`). The Arabic letter mark, which fx writes as
        // itself, is named in this heading, so its value keeps its row too.
        for (tool, input, shown, row) in [
            (
                "terminal",
                json!({"action": "exec", "command": "echo A\u{202e}B"}),
                command("echo A\u{202e}B"),
                Some(r"    command: echo A\u{202e}B"),
            ),
            (
                "terminal",
                json!({"action": "exec", "command": "echo A\u{061c}B"}),
                command("echo A\u{061c}B"),
                Some(r"    command: echo A\u{061c}B"),
            ),
            (
                "terminal",
                json!({"action": "exec", "command": "echo plain"}),
                command("echo plain"),
                None,
            ),
            (
                "read_file",
                json!({"path": "a\u{2066}b.txt"}),
                read("a\u{2066}b.txt"),
                Some(r"    path: a\u{2066}b.txt"),
            ),
            (
                "read_file",
                json!({"path": "plain.txt"}),
                read("plain.txt"),
                None,
            ),
            // A character a terminal draws wider than it is counted
            // (`super::drawn_wider`): the heading holds it raw, as fx's
            // does, and the argument row names it (`drawn_wider_named`), so
            // the value is not found in the heading and its row stays -- the
            // name is on the screen once.
            (
                "read_file",
                json!({"path": "\u{261d}x\u{2e3a}.txt"}),
                read("\u{261d}x\u{2e3a}.txt"),
                Some(r"    path: \u{261d}x\u{2e3a}.txt"),
            ),
        ] {
            let mut record = record();
            record.tool_started("c", &shown);
            record.observe(&UiEvent::ToolDetail {
                call_id: "c".into(),
                detail: Detail::Arguments(arguments(tool, &input)).made_inert(),
            });
            record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
            let rows = screen_at(&record, 120);
            let arguments: Vec<&String> = rows
                .iter()
                .filter(|line| line.starts_with(DETAIL) && *line != TIME)
                .collect();
            match row {
                Some(row) => assert_eq!(arguments, [row], "{input}"),
                None => assert_eq!(arguments, Vec::<&String>::new(), "{input}"),
            }
        }
        // However long: the line holds the whole command (v0.0.21; v0.0.16
        // looked in the first 120 bytes of it).
        for length in [120, 121, 150] {
            let text = format!("echo {}", "a".repeat(length - 5));
            let mut record = record();
            record.tool_started("c", &command(&text));
            with_arguments(
                &mut record,
                "c",
                "terminal",
                &json!({"action": "exec", "command": text}),
            );
            record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
            assert_eq!(
                &screen_at(&record, 200)[..3],
                [format!("\u{25cf} Ran {text}").as_str(), TIME, ""]
            );
        }
    }

    #[test]
    fn a_command_read_only_in_part_hides_no_argument_by_the_mark_that_says_so() {
        // CALLROW-SAFEc: fx stops reading a command at 14 400 bytes and marks
        // nothing (`formatRunCommandDetailBounded`, `src/core/tooling/
        // tool_presentation.zig:441-445@481104fd`): `ls`, 14 400 line breaks
        // and `x` is `ls`, which holds no `.`, so `cwd: .` keeps its row on
        // fx. The line here ends `...` (`call-row-source-cut`), which is no
        // place to find the `.` in.
        let text = format!("ls{}x", "\n".repeat(14_400));
        let input = json!({"action": "exec", "command": text, "cwd": "."});
        let mut record = record();
        record.tool_started("c", &command(&text));
        with_arguments(&mut record, "c", "terminal", &input);
        record.tool_finished("c", &finished(true, "", Outcome::Exited(0), None));
        // The whole record: the `command:` row is 14 400 rows of its own.
        let rows = plain(&record.rows(120, 20_000, DARK, None));
        assert!(
            rows.contains(&"\u{25cf} Ran ls...".to_string()),
            "{rows:#?}"
        );
        assert!(rows.contains(&"    cwd: .".to_string()), "{rows:#?}");
    }

    #[test]
    fn an_entry_is_laid_out_again_only_for_a_change_of_its_own_the_width_or_the_colours() {
        // A frame of the record costs what changed: T-U4 round 3's reading of
        // a group whose every member was laid out again for each that joined.
        const LIGHT: Palette = Palette { mode: Mode::Light };
        let mut record = record();
        record.tool_started(
            "big",
            &read::GLOB_FILES.shown(&json!({ "pattern": "x".repeat(4000) })),
        );
        for index in 0..5 {
            let id = format!("r{index}");
            record.tool_started(&id, &read("a.txt"));
            record.tool_finished(&id, &finished(true, "", Outcome::Finished, None));
        }
        let laid = |record: &FullTranscript, cols: u16, palette: Palette| {
            let _ = record.measure(cols, palette);
            record.laid.replace(0)
        };
        assert_eq!(laid(&record, 120, DARK), 6, "the first layout");
        assert_eq!(laid(&record, 120, DARK), 0, "laid out already");
        record.tool_started("late", &read("b.txt"));
        assert_eq!(laid(&record, 120, DARK), 1, "after a call joined");
        record.tool_finished("big", &finished(true, "", Outcome::Finished, None));
        assert_eq!(laid(&record, 120, DARK), 1, "after the first settled");
        assert_eq!(laid(&record, 120, LIGHT), 7, "after a theme switch");
        assert_eq!(laid(&record, 100, LIGHT), 7, "after a resize");
    }

    /// ARGROW-CACHE: calls that each have an argument their line does
    /// not show -- a pattern of many words that holds a scalar a terminal draws wider and a control; a command's `cwd`; four
    /// reads' notes, one of them of three lines -- each through the channel's
    /// spelling, and `late`'s too when it has joined.
    fn a_group_with_arguments(record: &mut FullTranscript, late: bool) {
        let pattern = format!(
            "{} \u{261d} \u{9b} {}",
            "x".repeat(3000),
            "word ".repeat(400)
        );
        let given = |record: &mut FullTranscript, id: &str, tool: &str, input: &Value| {
            record.observe(&UiEvent::ToolDetail {
                call_id: id.into(),
                detail: Detail::Arguments(arguments(tool, input)).made_inert(),
            });
        };
        let input = json!({ "pattern": pattern });
        record.tool_started("big", &read::GLOB_FILES.shown(&input));
        given(record, "big", "glob_files", &input);
        record.tool_finished("big", &finished(true, "", Outcome::Finished, None));
        let input = json!({"action": "exec", "command": "ls -la src", "cwd": "sub"});
        record.tool_started("ls", &command("ls -la src"));
        given(record, "ls", "terminal", &input);
        record.tool_finished("ls", &finished(true, "", Outcome::Exited(0), None));
        for index in 0..4 {
            let id = format!("r{index}");
            let note = if index == 2 {
                format!("one\n\n{}", "three ".repeat(60))
            } else {
                format!("n{index}")
            };
            let input = json!({"path": "a.txt", "note": note});
            record.tool_started(&id, &read("a.txt"));
            given(record, &id, "read_file", &input);
            record.tool_finished(&id, &finished(true, "", Outcome::Finished, None));
        }
        if late {
            let input = json!({"path": "b.txt", "note": "late"});
            record.tool_started("late", &read("b.txt"));
            given(record, "late", "read_file", &input);
        }
    }

    #[test]
    fn ctrl_o_wraps_a_calls_arguments_once_for_a_width_and_not_again_for_a_join_or_a_theme() {
        // ARGROW-CACHE (train 6, join check 2): a call that settles, a theme
        // switch and a resize each wrapped its arguments again: 1.4 s for a
        // 4 Mi U+009B pattern. Each argument is wrapped once for the width it is
        // shown at, and again only when that width or the argument changes;
        // every layout is the record laid out from nothing.
        const LIGHT: Palette = Palette { mode: Mode::Light };
        let fresh = |late: bool, cols: u16, palette: Palette| {
            let mut record = record();
            a_group_with_arguments(&mut record, late);
            record.all_rows(cols, palette)
        };
        let mut record = record();
        a_group_with_arguments(&mut record, false);
        let first = record.all_rows(120, DARK);
        assert_eq!(first, fresh(false, 120, DARK), "the first layout");
        assert!(
            plain(&first).contains(&"    cwd: sub".to_string()),
            "{:#?}",
            plain(&first)
        );
        assert_eq!(record.arguments_wrapped.get(), 6, "the first layout");
        let _ = record.measure(120, DARK);
        assert_eq!(record.arguments_wrapped.get(), 6, "laid out already");
        // A call joins: its own argument, and nobody else's.
        record.tool_started("late", &read("b.txt"));
        record.observe(&UiEvent::ToolDetail {
            call_id: "late".into(),
            detail: Detail::Arguments(arguments(
                "read_file",
                &json!({"path": "b.txt", "note": "late"}),
            ))
            .made_inert(),
        });
        assert_eq!(record.all_rows(120, DARK), fresh(true, 120, DARK), "joined");
        assert_eq!(record.arguments_wrapped.get(), 7, "after a call joined");
        // The other theme: the same rows in its colours, nothing wrapped.
        assert_eq!(
            record.all_rows(120, LIGHT),
            fresh(true, 120, LIGHT),
            "light"
        );
        assert_eq!(record.arguments_wrapped.get(), 7, "after a theme switch");
        assert_eq!(record.all_rows(120, DARK), fresh(true, 120, DARK), "dark");
        assert_eq!(record.arguments_wrapped.get(), 7, "and back");
        // Narrower: every argument again; and back, again, byte for byte.
        assert_eq!(
            record.all_rows(100, LIGHT),
            fresh(true, 100, LIGHT),
            "narrow"
        );
        assert_eq!(record.arguments_wrapped.get(), 14, "after a resize");
        let back = record.all_rows(120, DARK);
        assert_eq!(back, fresh(true, 120, DARK), "back at 120");
        assert_eq!(record.arguments_wrapped.get(), 21, "after the resize back");
        // An argument that changes is wrapped again, and only it.
        record.observe(&UiEvent::ToolDetail {
            call_id: "r1".into(),
            detail: Detail::Arguments(arguments(
                "read_file",
                &json!({"path": "a.txt", "note": "changed"}),
            ))
            .made_inert(),
        });
        let changed = record.all_rows(120, DARK);
        assert!(
            plain(&changed).contains(&"    note: changed".to_string()),
            "{:#?}",
            plain(&changed)
        );
        assert!(!plain(&changed).contains(&"    note: n1".to_string()));
        assert_eq!(record.arguments_wrapped.get(), 22, "after r1's changed");
    }

    /// [`indented`] with every row painted as it is wrapped: what a row was
    /// before the rows were kept unpainted ([`Indented`]).
    fn painted_at_once(text: &str, cols: u16, palette: Palette) -> Vec<String> {
        let indent = wrap::width(DETAIL);
        let width = cols.saturating_sub(indent).max(1);
        let mut rows = Vec::new();
        for line in text.split('\n') {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                rows.push(grey("", cols, palette));
                continue;
            }
            let (laid, tabs) = super::super::prose::literal_layout(line, width, indent);
            let mut next = 0usize;
            for row in laid {
                let wrap::Row { start, end, .. } = row;
                let mut piece = String::with_capacity(end - start);
                let mut written = start;
                while let Some(&(at, cells)) = tabs.get(next) {
                    if at >= end {
                        break;
                    }
                    next += 1;
                    if at < start {
                        continue;
                    }
                    piece.push_str(&line[written..at]);
                    piece.extend(std::iter::repeat_n(' ', cells));
                    written = at + 1;
                }
                piece.push_str(&line[written..end]);
                let piece = piece.trim_end_matches([' ', '\n']);
                rows.push(grey(clip(piece, width), cols, palette));
            }
        }
        rows
    }

    #[test]
    fn rows_kept_unpainted_are_the_rows_painted_at_once() {
        // ARGROW-CACHE: an argument's rows are wrapped once and painted when
        // shown, a row at a time; a command's are wrapped and painted at
        // once. Both are the same rows, at every width from one
        // column -- a screen narrower than the indent included.
        const LIGHT: Palette = Palette { mode: Mode::Light };
        let mut rng = wrap::corpus::Rng(0x5851_f42d_4c95_7f2d);
        for round in 0..600 {
            let runs = 1 + rng.below(20);
            let mut text = rng.text(runs);
            if round % 5 == 0 {
                text = format!("note: \n\n{text}\n");
            }
            for cols in [1u16, 2, 3, 4, 7, 20, 41, 120] {
                for palette in [DARK, LIGHT] {
                    let was = painted_at_once(&text, cols, palette);
                    assert_eq!(indented(&text, cols, palette), was, "{text:?} at {cols}");
                    let kept = Indented::new(Rc::from(text.as_str()), text.len(), cols);
                    // Between rows of the entry's own, as an entry holds them.
                    let mut rows = Rows::default();
                    rows.push("line".into());
                    rows.run(Run::Indented(Rc::new(kept), palette));
                    rows.push("after".into());
                    let mut whole: Vec<String> = vec!["line".into()];
                    whole.extend(was.iter().cloned());
                    whole.push("after".into());
                    assert_eq!(rows.len(), whole.len());
                    assert_eq!(rows.to_vec(), whole, "{text:?} at {cols}, kept");
                    // And any window of it.
                    let from = rng.below(whole.len() + 1);
                    let to = from + rng.below(whole.len() + 1 - from);
                    let mut window = Vec::new();
                    rows.copy(from, to, &mut window);
                    assert_eq!(
                        window,
                        whole[from..to],
                        "{text:?} at {cols}, rows {from}..{to}"
                    );
                }
            }
        }
    }
}
