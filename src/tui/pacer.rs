//! The pacer: answer text in as the provider sends it, out a frame at a time.
//!
//! A provider sends a few characters at a time, many times a frame, and an
//! update for each would cost the terminal more than it shows. So text is
//! queued as it arrives and released **whole**, at most once in a
//! [`REVEAL_FRAME`]: what the screen has is what had arrived when the frame
//! began. The first text after a pause waits for nothing, and neither does the
//! end of an answer. (Until v0.0.21 upstream spread a burst out at 400 to 5000
//! characters a second; its pacer has no rate now, and releases what is
//! complete on every tick: `drain`, `pacer.zig:1001-1096@v0.0.21`.)
//!
//! Two rules make that safe:
//!
//! * **An escape sequence is emitted whole or not at all.** One whose end has
//!   not arrived waits for it. Half a `CSI` on a terminal is not half a
//!   colour: it is a terminal that swallows the next character it is given.
//! * **What the band's repaint closed is re-opened.** Every frame repaints the
//!   whole band, and a painter that ends its rows with a reset (Task 15's
//!   palette; `plan:3515`) turns the terminal's attributes off between two
//!   halves of one sentence. [`SgrState`] remembers what the emitted text left
//!   open and [`reopen`](SgrState::reopen) is prefixed to the next emission, so
//!   the second half of a bold line is still bold.
//!
//! **Nothing is dropped and nothing is unbounded.** The queue is a plain
//! `String`, so the bound is not here: it is at the door. `Shell` refuses to
//! take another `UiEvent` off the channel while [`pending`](Pacer::pending) is
//! at or past `shell::PACED_BACKLOG`, the channel then fills, and the runtime
//! parks in its `send().await` -- real backpressure to the socket instead of a
//! buffer that grows until the answer ends. The other end of the promise is
//! [`drain`](Pacer::drain): a session on its way out emits the whole queue at
//! once, because Phase 1 never repaints a document row and text still held here
//! when the band comes down would be text the user never sees.

use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;

/// How long text waits for the text behind it, at most: one frame of a 60 Hz
/// screen (`reveal_frame_ns`, `pacer.zig:64@v0.0.21`).
pub(crate) const REVEAL_FRAME: Duration = Duration::from_millis(16);

/// The queue, the clock, and what the last emission left open.
pub(crate) struct Pacer {
    /// The text waiting to be released, oldest first.
    queue: String,
    /// When text was last released.
    last: Option<Instant>,
    /// Whether the turn that is filling the queue has ended.
    finished: bool,
    /// Whether the clock is stopped.
    paused: bool,
    /// The attributes the emitted text has left open.
    sgr: SgrState,
}

impl Pacer {
    pub(crate) fn new() -> Self {
        Self {
            queue: String::new(),
            last: None,
            finished: false,
            paused: false,
            sgr: SgrState::default(),
        }
    }

    /// Adds answer text to the queue.
    ///
    /// Text arriving **un-finishes** the pacer: a second turn's deltas can land
    /// behind the tail of the first one's, and its sequences may still be
    /// completed.
    pub(crate) fn enqueue(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.finished = false;
        self.queue.push_str(text);
    }

    /// The turn is over: what is left waits for nothing.
    pub(crate) fn finish(&mut self) {
        self.finished = true;
    }

    /// Holds the text back while a decision is pending, and lets it go on.
    ///
    /// Task 17's approval panel is the caller; nothing in this phase pauses,
    /// because nothing in this phase can ask a question.
    #[allow(dead_code)]
    pub(crate) fn pause(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// How many bytes are still waiting.
    pub(crate) fn pending(&self) -> usize {
        self.queue.len()
    }

    /// Whether text that has arrived waits for its frame: the last one was
    /// less than a [`REVEAL_FRAME`] ago.
    pub(crate) fn waits(&self, now: Instant) -> bool {
        let shown = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < REVEAL_FRAME);
        shown && !self.finished && !self.queue.is_empty()
    }

    /// Releases all that has arrived, or `None` when that is nothing or the
    /// last release was less than a [`REVEAL_FRAME`] ago.
    pub(crate) fn tick(&mut self, now: Instant) -> Option<String> {
        if self.paused || self.waits(now) {
            return None;
        }
        let text = self.take();
        if text.is_empty() {
            return None;
        }
        self.last = Some(now);
        Some(self.wrapped(text))
    }

    /// Releases the whole queue at once, or `None` when it is empty.
    ///
    /// The exit's, and the reason it exists is the one that makes every other
    /// rule here safe: this module holds text the runtime has already produced,
    /// Phase 1 never repaints a document row, and a session that came down
    /// holding a backlog would have eaten the end of an answer. Not a tick with
    /// a large clock -- a pause must not be able to hold text back from an exit
    /// either.
    pub(crate) fn drain(&mut self) -> Option<String> {
        if self.queue.is_empty() {
            return None;
        }
        let text = std::mem::take(&mut self.queue);
        self.last = None;
        Some(self.wrapped(text))
    }

    /// Throws the queue away, because the screen it was going to be written on
    /// is being erased.
    ///
    /// `/clear` is the only caller and the only justification: the user asked
    /// for the screen *and* the terminal's scrollback to go, and text held here
    /// belongs to the answer they are erasing. Dribbling it onto the blank
    /// screen afterwards would be the surprise, not the loss.
    pub(crate) fn forget(&mut self) {
        self.queue.clear();
        self.last = None;
        self.sgr = SgrState::default();
    }

    /// One emission: the attributes the last one left open, then the text.
    ///
    /// The prefix is unconditional rather than asked of the band, and that is a
    /// simplification with a proof behind it rather than a shortcut. Re-opening
    /// an attribute the terminal already has is a no-op -- SGR is idempotent --
    /// so the only cost of writing it when no repaint intervened is its bytes;
    /// and in this phase a repaint always does intervene, because every append
    /// asks for a frame (`shell::Shell::owe`). Asking the band would be a
    /// second thing to keep true for no change in what reaches the screen.
    fn wrapped(&mut self, text: String) -> String {
        let reopen = self.sgr.reopen();
        self.sgr.observe(&text);
        if reopen.is_empty() {
            return text;
        }
        let mut out = reopen;
        out.push_str(&text);
        out
    }

    /// Takes the queue, up to a sequence whose end has not arrived.
    fn take(&mut self) -> String {
        // Waiting for the rest is right while more text is coming and wrong
        // once it is not: nothing would ever complete it, and the tail of the
        // answer would be held forever behind it.
        let unfinished = if self.finished {
            Unfinished::Take
        } else {
            Unfinished::Wait
        };
        let end = cut(&self.queue, self.queue.len(), unfinished);
        let tail = self.queue.split_off(end);
        std::mem::replace(&mut self.queue, tail)
    }
}

/// What a cut should do with a sequence at the end of the text that has not
/// finished arriving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unfinished {
    /// Stop before it. More text is coming and will complete it.
    Wait,
    /// Take it. Either nothing more is coming, or the caller is dividing text
    /// it already holds whole and the next piece continues it.
    Take,
}

/// How much of `text` may be taken without cutting one of the terminal's own
/// units in half.
///
/// At most `limit` bytes, and never inside a grapheme cluster or an escape
/// sequence -- so the answer is always a `char` boundary, which is the least of
/// it. **Zero is a real answer**: it is what a limit smaller than the first
/// unit gets, and a caller that must make progress has to say what it wants
/// done about that rather than assume it away.
///
/// One function because there are two callers with the same question and no
/// reason for two answers: [`Pacer::take`], which stops at a sequence still
/// arriving, and `super::bridge::slices`, dividing a delta by what one
/// `UiEvent` may carry.
pub(crate) fn cut(text: &str, limit: usize, unfinished: Unfinished) -> usize {
    let mut end = 0usize;
    while end < limit && end < text.len() {
        let step = unit_at(&text[end..], unfinished);
        if step == 0 || end + step > limit {
            break;
        }
        end += step;
    }
    end
}

/// How many bytes the **indivisible unit** at the head of `text` takes: a whole
/// escape sequence, or a whole grapheme cluster.
///
/// Zero only for empty text, or for a sequence that has not finished arriving
/// when the caller said it would rather [`Unfinished::Wait`] for the rest. Any
/// other non-empty text has a first unit of at least one byte, which is what
/// lets a caller dividing a string guarantee progress.
///
/// **Neither unit has a maximum size.** A grapheme cluster is a base and as
/// many combining marks as somebody cared to write; an escape sequence runs to
/// its final byte, and an `OSC` runs to a `BEL` or an `ESC \` that a hostile or
/// broken producer need never send. Nothing in this crate bounds either on the
/// provider's path -- `super::input`'s `MOST_BYTES` is 32, but that is the
/// **keyboard** decoder and provider text does not pass through it. A caller
/// that needs a bound has to decide what to do when one unit is bigger than it
/// (`super::bridge::slices` does, and says so).
pub(crate) fn unit_at(text: &str, unfinished: Unfinished) -> usize {
    if text.is_empty() {
        return 0;
    }
    if text.starts_with(ESCAPE) {
        return match escape(text) {
            Escape::Complete(len) => len,
            Escape::Incomplete if unfinished == Unfinished::Wait => 0,
            Escape::Incomplete => text.len(),
        };
    }
    text.graphemes(true).next().map_or(text.len(), str::len)
}

/// The byte that begins every sequence this module refuses to split.
const ESCAPE: char = '\u{1b}';

/// What is at the front of the queue when it begins with an `ESC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Escape {
    /// A whole sequence, this many bytes long.
    Complete(usize),
    /// The beginning of one. The rest has not arrived.
    Incomplete,
}

/// The escape sequence at the head of `text`, which must begin with `ESC`.
///
/// Deliberately generous about *what* a sequence is and exact about where one
/// ends: the question here is only "how many bytes travel together", and the
/// answer has to be right for sequences this crate will never write, because
/// the text is a provider's. A shape this does not know is one byte -- the
/// `ESC` alone -- which is the reading that cannot swallow text that follows.
fn escape(text: &str) -> Escape {
    let bytes = text.as_bytes();
    let Some(&second) = bytes.get(1) else {
        return Escape::Incomplete;
    };
    match second {
        // CSI: parameter and intermediate bytes, then one final byte.
        b'[' => {
            for (index, &byte) in bytes.iter().enumerate().skip(2) {
                match byte {
                    0x20..=0x3f => {}
                    0x40..=0x7e => return Escape::Complete(index + 1),
                    // Anything else ends the sequence without finishing it: the
                    // `ESC` travels alone and the rest is ordinary text.
                    _ => return Escape::Complete(1),
                }
            }
            Escape::Incomplete
        }
        // OSC: a string terminated by `BEL` or by `ESC \`.
        b']' => {
            for (index, &byte) in bytes.iter().enumerate().skip(2) {
                if byte == 0x07 {
                    return Escape::Complete(index + 1);
                }
                if byte == 0x1b {
                    return match bytes.get(index + 1) {
                        Some(b'\\') => Escape::Complete(index + 2),
                        Some(_) => Escape::Complete(1),
                        None => Escape::Incomplete,
                    };
                }
            }
            Escape::Incomplete
        }
        // `ESC` + intermediates + a final byte, such as a charset selection.
        0x20..=0x2f => {
            for (index, &byte) in bytes.iter().enumerate().skip(2) {
                match byte {
                    0x20..=0x2f => {}
                    0x30..=0x7e => return Escape::Complete(index + 1),
                    _ => return Escape::Complete(1),
                }
            }
            Escape::Incomplete
        }
        // A two-byte escape.
        0x30..=0x7e => Escape::Complete(2),
        // A control byte after an `ESC` is not part of a sequence.
        _ => Escape::Complete(1),
    }
}

/// Whether `text` -- a whole sequence, as [`escape`] measured one -- is an
/// `SGR`: `CSI`, digits and separators, and a final `m`.
///
/// The one shape a row is allowed to carry, and the reason the test is on the
/// *whole* sequence rather than on its first bytes: `CSI ? 2 5 l` and `CSI 2 J`
/// are the same three opening bytes as a colour, and they hide the cursor and
/// erase the screen.
///
/// **This is the SGR *grammar*, not the render allowlist.** It answers "is this
/// sequence an SGR at all", which is the question [`SgrState`] asks of a
/// provider's stream -- every attribute a provider can open, so that the model
/// of what is switched on stays a model of the whole vocabulary. What a *row*
/// may carry is the narrower question, and [`is_palette_sgr`] is that one.
pub(crate) fn is_sgr(text: &str) -> bool {
    let Some(body) = text.strip_prefix("\u{1b}[") else {
        return false;
    };
    let Some(params) = body.strip_suffix('m') else {
        return false;
    };
    params
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b';' || byte == b':')
}

/// How many bytes the colour instruction at the head of `text` takes, when
/// that is what is there.
///
/// The one question the painters ask this module. A colour is the single shape
/// of escape sequence a row may carry ([`super::frame::row_text`]), and it is
/// also the single shape that must cost no columns and never be cut
/// ([`super::wrap::width`]) -- two callers, one answer, so a row cannot be
/// measured by one rule and cut by another.
pub(crate) fn colour_at(text: &str) -> Option<usize> {
    if !text.starts_with(ESCAPE) {
        return None;
    }
    match escape(text) {
        Escape::Complete(len) if is_palette_sgr(&text[..len]) => Some(len),
        _ => None,
    }
}

/// Whether `text` is one of the shapes the band's own painters emit.
///
/// **The render allowlist, narrowed to upstream's text vocabulary**
/// (`c1db919`: `core/agent/presentation/ansi.zig`, `core/shared/theme.zig`):
/// one SGR made of groups, each of which is one of
///
/// * a reset or a foreground default: `0`, `39`, and the bare `CSI m`;
/// * a text attribute and its close: bold/dim `1`/`2`/`22`, italic `3`/`23`,
///   underline `4`/`24`, strike `9`/`29` -- what the assistant's markdown,
///   the welcome line's brand and a statusline label are written in -- and
///   reverse video `7`/`27`, the one-cell caret upstream paints in a draft it
///   owns (`writeSelectedFreeformOptionLines`, `question_ui.zig:323-399`;
///   `writeApprovalDraft`, `approval_ui.zig:1655-1675`) and the composer's
///   selection (`appendLayoutUnit`, `input_presentation.zig:995-1021`;
///   `super::theme::Palette::reverse`);
/// * `38 ; 5 ; <n>` -- a 256-colour foreground, every grey the palette and
///   the highlighter paint;
/// * `38 ; 2 ; <r> ; <g> ; <b>` -- a direct-colour foreground, the Ultra
///   mark's yellow (`super::theme::ULTRA_TRUECOLOR`);
/// * `48 ; 5 ; <n>`, `48 ; 2 ; <r> ; <g> ; <b>` and `49` -- a background: the
///   `@` file picker's marked row in fx's own theme, and whatever a theme file
///   gives one (`theme.zig:10-11`);
/// * `30`-`37` and `90`-`97` -- the terminal's own sixteen as a foreground,
///   which the `off` theme is made of. As a background they are none: no theme
///   writes one;
/// * `38 ; 9 ; <n>` -- a slot's name (`super::theme::Slot::tag`), which the
///   painter writes in place of a colour and [`super::theme::Pen`] takes out
///   again. A row may carry it and a terminal never sees it: `super::check`
///   refuses it on the wire;
///
/// The attributes this drops are the ones with a cost: `conceal` makes a row
/// invisible and `blink` makes it move. None of them is in upstream's
/// assistant or footer text, and an allowlist wider than what is emitted is
/// untested surface. A background would repaint the width an `EL` erases,
/// which is why `super::grid` closes every attribute before it writes one.
/// Reverse video is admitted only because upstream's footer does paint it --
/// a caret cell, a selected run, closed on the same row -- and provider text
/// never reaches here with an escape in it (`super::bridge::inert`).
/// [`SgrState`] models every attribute this admits, so a row that ends with
/// one open is closed and reopened like a colour is.
fn is_palette_sgr(text: &str) -> bool {
    let Some(body) = text.strip_prefix("\u{1b}[") else {
        return false;
    };
    let Some(params) = body.strip_suffix('m') else {
        return false;
    };
    if params.is_empty() {
        return true;
    }
    let mut params = params.split(';');
    while let Some(group) = params.next() {
        match group {
            "0" | "1" | "2" | "3" | "4" | "7" | "9" | "22" | "23" | "24" | "27" | "29" | "39"
            | "49" => {}
            "30" | "31" | "32" | "33" | "34" | "35" | "36" | "37" | "90" | "91" | "92" | "93"
            | "94" | "95" | "96" | "97" => {}
            "38" | "48" => {
                // The number of parameters each colour shape carries after its
                // selector. Each one a terminal reads as a number, and nothing
                // else: an empty one is a zero to a terminal, and a `38;5;`
                // with the index left off is not a colour this crate writes.
                let wanted = match (group, params.next()) {
                    (_, Some("5")) | ("38", Some("9")) => 1,
                    (_, Some("2")) => 3,
                    _ => return false,
                };
                for _ in 0..wanted {
                    match params.next() {
                        Some(param)
                            if !param.is_empty()
                                && param.bytes().all(|byte| byte.is_ascii_digit()) => {}
                        _ => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

/// `sgr` -- one that [`colour_at`] measured -- without its colours, the
/// defaults among them, for a session that draws none
/// ([`super::theme::colours_on`]): `CSI 1;38;5;255 m` is `CSI 1 m`.
///
/// Nothing at all once nothing is left, never a bare `CSI m`, which is a reset
/// (`writeSgrWithoutColors`, `engine.zig:3908-3944@v0.0.21`).
pub(crate) fn sgr_without_colour(sgr: &str) -> String {
    let body = &sgr["\u{1b}[".len()..sgr.len() - "m".len()];
    if body.is_empty() {
        return sgr.to_string();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut params = body.split(';');
    while let Some(param) = params.next() {
        match param.parse::<u16>().unwrap_or(0) {
            // `38;5;n` and `38;2;r;g;b`: the numbers behind it are its own.
            38 | 48 | 58 => {
                let operands = match params.next() {
                    Some("5" | "9") => 1,
                    Some("2") => 3,
                    _ => 0,
                };
                for _ in 0..operands {
                    params.next();
                }
            }
            30..=49 | 59 | 90..=107 => {}
            _ => kept.push(param),
        }
    }
    if kept.is_empty() {
        return String::new();
    }
    format!("\u{1b}[{}m", kept.join(";"))
}

/// How many bytes the escape sequence at the head of `text` takes, complete or
/// not, when that is what is there.
///
/// The complement of [`colour_at`] for the painter that has to *remove* what it
/// may not write: a truncated sequence is measured to the end of the text
/// rather than left behind, because the bytes of half a `CSI` are exactly the
/// ones that would take the rest of the sequence from the row after it.
pub(crate) fn escape_at(text: &str) -> Option<usize> {
    if !text.starts_with(ESCAPE) {
        return None;
    }
    match escape(text) {
        Escape::Complete(len) => Some(len),
        Escape::Incomplete => Some(text.len()),
    }
}

/// What the emitted text has left switched on.
///
/// Kept as a small set of **slots** rather than as a list of the sequences that
/// were seen, and that is the difference between a model and a recording. A
/// recording of a stream that changed colour a thousand times is a thousand
/// sequences long and grows with the answer; the slots are nine, because
/// turning a colour on twice leaves one colour on. Every parameter is
/// canonicalized into its own sequence, so `CSI 1;31 m` and `CSI 1 m CSI 31 m`
/// leave the same state -- which is what makes the state a fact about the
/// terminal rather than about how the provider chose to spell it.
///
/// A parameter this does not model is **dropped** rather than kept: replaying a
/// sequence whose meaning is unknown is how a re-open turns into a second
/// instruction, and the cost of not replaying one is a lost attribute rather
/// than a terminal doing something nobody asked for.
///
/// **And the hyperlink**, which is not an SGR but is state the same way: an
/// OSC 8 open stays in force across text until a close, so a row cut out of a
/// linked run starts outside the link unless it is reopened, exactly as it
/// starts uncoloured unless its colour is. Only a link
/// [`super::hyperlink::link_at`] admits is ever held -- one it refuses is
/// dropped by the painter, so the terminal never enters it -- and an SGR reset
/// does not close it, because on a terminal it does not.
#[derive(Debug, Default, Clone)]
pub(crate) struct SgrState {
    /// The open slots, in the order they were opened, so a replay reproduces
    /// the order the provider wrote.
    open: Vec<(Slot, String)>,
    /// The link the text left open, as the sequence that opens it again.
    /// Shared rather than owned per copy: a linked run puts this state into
    /// every cell it paints (`super::grid::Cell`).
    link: Option<std::sync::Arc<str>>,
}

/// One thing SGR can be in two states about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Intensity,
    Italic,
    Underline,
    Blink,
    Reverse,
    Conceal,
    Strike,
    Foreground,
    Background,
}

impl SgrState {
    /// Reads `chunk` for the attributes it opens and closes.
    pub(crate) fn observe(&mut self, chunk: &str) {
        let mut rest = chunk;
        while let Some(at) = rest.find(ESCAPE) {
            rest = &rest[at..];
            let len = match escape(rest) {
                Escape::Complete(len) => len,
                Escape::Incomplete => return,
            };
            let (sequence, tail) = rest.split_at(len);
            if is_sgr(sequence) {
                self.apply(sequence);
            } else if let Some((_, link)) = super::hyperlink::link_at(sequence) {
                self.link = match link {
                    super::hyperlink::Hyperlink::Open { .. } => {
                        Some(std::sync::Arc::from(sequence))
                    }
                    super::hyperlink::Hyperlink::Close => None,
                };
            }
            rest = tail;
        }
    }

    /// The foreground colour this state would paint a cell in.
    ///
    /// **The expected side of [`super::check`]'s comparison, and it must not
    /// call [`Self::reopen`].** The emitted bytes *are* `reopen()`'s output, so
    /// a checker whose expectation came from the same function would compare a
    /// value with itself: an assembly defect would move both sides equally and
    /// cancel. This reads the one slot it needs, in the spelling that slot was
    /// stored in, and the wire is decoded by a parser written apart from this
    /// one.
    ///
    /// A slot holding anything but the three shapes this crate emits is an
    /// error rather than a shrug: a cell whose colour cannot be read is a cell
    /// no comparison can be made about, and making none is how a colour defect
    /// stays invisible. **No foreground slot is [`Color::Default`]**, which is
    /// what a fresh terminal paints in.
    pub(crate) fn color(&self) -> Result<super::check::Color, super::check::MalformedSlot> {
        use super::check::{number, Color, MalformedSlot};

        let Some((_, sequence)) = self
            .open
            .iter()
            .find(|(slot, _)| matches!(slot, Slot::Foreground))
        else {
            return Ok(Color::Default);
        };
        let body = sequence
            .strip_prefix("\u{1b}[")
            .and_then(|body| body.strip_suffix('m'))
            .ok_or(MalformedSlot)?;
        // The terminal's own sixteen are the first of its 256.
        match body.parse::<u8>() {
            Ok(code @ 30..=37) => return Ok(Color::Indexed(code - 30)),
            Ok(code @ 90..=97) => return Ok(Color::Indexed(code - 90 + 8)),
            _ => {}
        }
        let mut params = body.split(';');
        if params.next() != Some("38") {
            return Err(MalformedSlot);
        }
        let color = match params.next() {
            Some("5") => {
                Color::Indexed(number(params.next().ok_or(MalformedSlot)?).ok_or(MalformedSlot)?)
            }
            Some("2") => Color::Rgb(
                number(params.next().ok_or(MalformedSlot)?).ok_or(MalformedSlot)?,
                number(params.next().ok_or(MalformedSlot)?).ok_or(MalformedSlot)?,
                number(params.next().ok_or(MalformedSlot)?).ok_or(MalformedSlot)?,
            ),
            _ => return Err(MalformedSlot),
        };
        if params.next().is_some() {
            return Err(MalformedSlot);
        }
        Ok(color)
    }

    /// The sequences that put a fresh terminal back into this state: the
    /// attributes, then the link -- upstream's order when it carries a link
    /// onto the next row (`assistant_wrap.zig:1306-1311`).
    pub(crate) fn reopen(&self) -> String {
        let mut out = self.attributes();
        if let Some(link) = &self.link {
            out.push_str(link);
        }
        out
    }

    /// The SGR half of [`Self::reopen`]: the attributes alone.
    pub(crate) fn attributes(&self) -> String {
        self.open
            .iter()
            .map(|(_, sequence)| sequence.as_str())
            .collect()
    }

    /// The link this state holds open, as the sequence that opens it.
    ///
    /// **The expected side of [`super::check`]'s link comparison**, read from
    /// the slot rather than from [`Self::reopen`] for the reason
    /// [`Self::color`] is: the wire side is decoded by a parser of its own.
    pub(crate) fn link(&self) -> Option<&std::sync::Arc<str>> {
        self.link.as_ref()
    }

    /// What takes a terminal in this state back to a fresh one: a reset for
    /// the attributes and a close for the link, each only when it is owed --
    /// upstream's order at the end of a wrapped row
    /// (`assistant_wrap.zig:1310`, `\x1b[0m\x1b]8;;\x1b\\`). A reset alone
    /// would leave the link open on whatever the next write paints.
    pub(crate) fn close(&self) -> String {
        let mut out = String::new();
        if !self.open.is_empty() {
            out.push_str("\u{1b}[0m");
        }
        if self.link.is_some() {
            out.push_str(super::hyperlink::CLOSE);
        }
        out
    }

    /// Applies one SGR sequence, parameter by parameter.
    fn apply(&mut self, sequence: &str) {
        let body = sequence
            .strip_prefix("\u{1b}[")
            .and_then(|body| body.strip_suffix('m'))
            .unwrap_or_default();
        // `CSI m` with no parameters at all is `CSI 0 m`.
        if body.is_empty() {
            self.open.clear();
            return;
        }
        let params: Vec<&str> = body.split(';').collect();
        let mut index = 0;
        while index < params.len() {
            // An empty parameter is a zero, which is how `CSI ;31 m` resets
            // before it colours.
            let code: u16 = params[index].parse().unwrap_or(0);
            // The extended colours carry their own parameters: `38;5;n` and
            // `38;2;r;g;b`. Taken whole or not at all, because a `2` left
            // behind as a parameter of its own is "dim".
            let taken = if matches!(code, 38 | 48 | 58) {
                match params.get(index + 1).map(|kind| kind.parse::<u16>()) {
                    Some(Ok(5 | 9)) => 3,
                    Some(Ok(2)) => 5,
                    _ => 1,
                }
            } else {
                1
            };
            let end = (index + taken).min(params.len());
            self.parameter(code, &params[index..end]);
            index = end.max(index + 1);
        }
    }

    /// One parameter, with whatever parameters belong to it.
    fn parameter(&mut self, code: u16, params: &[&str]) {
        match code {
            0 => self.open.clear(),
            1 | 2 => self.set(Slot::Intensity, params),
            3 => self.set(Slot::Italic, params),
            4 => self.set(Slot::Underline, params),
            5 | 6 => self.set(Slot::Blink, params),
            7 => self.set(Slot::Reverse, params),
            8 => self.set(Slot::Conceal, params),
            9 => self.set(Slot::Strike, params),
            22 => self.clear(Slot::Intensity),
            23 => self.clear(Slot::Italic),
            24 => self.clear(Slot::Underline),
            25 => self.clear(Slot::Blink),
            27 => self.clear(Slot::Reverse),
            28 => self.clear(Slot::Conceal),
            29 => self.clear(Slot::Strike),
            30..=38 | 90..=97 => self.set(Slot::Foreground, params),
            39 => self.clear(Slot::Foreground),
            40..=48 | 100..=107 => self.set(Slot::Background, params),
            49 => self.clear(Slot::Background),
            // Everything else -- the underline colours, the fonts, the
            // proportional-spacing pair -- is left out of the model on purpose.
            _ => {}
        }
    }

    /// Opens `slot`, spelled as the one sequence that reproduces it.
    fn set(&mut self, slot: Slot, params: &[&str]) {
        let sequence = format!("\u{1b}[{}m", params.join(";"));
        match self.open.iter_mut().find(|(open, _)| *open == slot) {
            Some(entry) => entry.1 = sequence,
            None => self.open.push((slot, sequence)),
        }
    }

    /// Closes `slot`. Nothing is replayed for it, because a fresh terminal is
    /// already in the state the closing sequence asks for.
    fn clear(&mut self, slot: Slot) {
        self.open.retain(|(open, _)| *open != slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `millis` after `start`.
    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn the_first_text_is_released_at_once_and_whole() {
        let mut pacer = Pacer::new();
        let start = Instant::now();
        assert_eq!(pacer.tick(start), None, "nothing has arrived");
        let answer = "x".repeat(4000);
        pacer.enqueue(&answer);
        assert_eq!(pacer.tick(at(start, 8)), Some(answer));
        assert_eq!(pacer.pending(), 0);
    }

    #[test]
    fn text_behind_a_release_waits_for_the_next_frame_and_all_of_it_goes_then() {
        let mut pacer = Pacer::new();
        let start = Instant::now();
        pacer.enqueue("one ");
        assert_eq!(pacer.tick(start).as_deref(), Some("one "));
        for (millis, word) in [(2, "two "), (8, "three "), (15, "four ")] {
            pacer.enqueue(word);
            assert_eq!(pacer.tick(at(start, millis)), None, "{millis} ms after it");
        }
        assert_eq!(
            pacer.tick(at(start, 16)).as_deref(),
            Some("two three four ")
        );
        // And after a pause there is nothing to wait for.
        pacer.enqueue("five");
        assert_eq!(pacer.tick(at(start, 900)).as_deref(), Some("five"));
    }

    #[test]
    fn the_end_of_an_answer_waits_for_no_frame() {
        let mut pacer = Pacer::new();
        let start = Instant::now();
        pacer.enqueue("almost ");
        assert!(pacer.tick(start).is_some());
        pacer.enqueue("done");
        assert_eq!(pacer.tick(at(start, 1)), None);
        pacer.finish();
        assert_eq!(pacer.tick(at(start, 2)).as_deref(), Some("done"));
        // The next turn's text waits as any text does.
        pacer.enqueue("next");
        assert_eq!(pacer.tick(at(start, 3)), None);
    }

    #[test]
    fn an_incomplete_escape_sequence_waits_for_its_end() {
        let mut pacer = Pacer::new();
        let start = Instant::now();
        pacer.enqueue("ab\u{1b}[3");
        assert_eq!(
            pacer.tick(start).as_deref(),
            Some("ab"),
            "half an escape sequence reached the terminal"
        );
        assert_eq!(pacer.tick(at(start, 16)), None);
        pacer.enqueue("1mcd");
        assert_eq!(
            pacer.tick(at(start, 32)).as_deref(),
            Some("\u{1b}[31mcd"),
            "the sequence and the text after it"
        );
        assert_eq!(pacer.pending(), 0);
    }

    #[test]
    fn a_paused_pacer_emits_nothing_and_loses_nothing() {
        let mut pacer = Pacer::new();
        let start = Instant::now();
        pacer.enqueue(&"x".repeat(600));
        pacer.pause(true);
        assert_eq!(pacer.tick(at(start, 500)), None);
        assert_eq!(pacer.pending(), 600);
        pacer.pause(false);
        assert_eq!(pacer.tick(at(start, 501)).map(|text| text.len()), Some(600));
    }

    #[test]
    fn open_attributes_are_reopened_after_another_painter_resets_them() {
        // The trap upstream left in a comment: the band's repaint writes
        // `\x1b[0m` between emissions, and the next chunk must not inherit
        // plain text where the model asked for bold red.
        let mut state = SgrState::default();
        state.observe("\u{1b}[1m\u{1b}[31mred");
        assert_eq!(state.reopen(), "\u{1b}[1m\u{1b}[31m");
        state.observe("\u{1b}[0mplain");
        assert_eq!(state.reopen(), "");
    }

    #[test]
    fn a_finished_turn_releases_a_sequence_that_will_never_be_completed() {
        // The deadlock the "wait for the rest of it" rule would otherwise be:
        // a provider that stopped mid-sequence is a provider that is not going
        // to finish it, and the text *after* it in the queue is the answer.
        let mut pacer = Pacer::new();
        let start = Instant::now();
        pacer.enqueue("ab\u{1b}[");
        assert_eq!(pacer.tick(start).as_deref(), Some("ab"));
        assert_eq!(
            pacer.tick(at(start, 30)),
            None,
            "an unfinished sequence left while the turn is still running"
        );
        pacer.finish();
        assert_eq!(
            pacer.tick(at(start, 60)).as_deref(),
            Some("\u{1b}["),
            "the queue was held forever behind a sequence nothing will finish"
        );
    }

    #[test]
    fn the_exit_takes_everything_that_is_left() {
        // Phase 1 never repaints a document row, so what is still here when the
        // band comes down is text the user will never see.
        let mut pacer = Pacer::new();
        pacer.enqueue(&"x".repeat(9000));
        pacer.pause(true);
        assert_eq!(
            pacer.drain().expect("the whole queue").len(),
            9000,
            "a paused pacer held an answer back from the exit"
        );
        assert_eq!(pacer.pending(), 0);
        assert_eq!(pacer.drain(), None);
    }

    #[test]
    fn an_emission_carries_the_attributes_the_one_before_it_left_open() {
        // The band repaints between two emissions and its rows end with a
        // reset, so the second half of a bold sentence has to say so again.
        let mut pacer = Pacer::new();
        pacer.enqueue("\u{1b}[1mbold");
        let first = pacer.drain().expect("the text");
        assert_eq!(first, "\u{1b}[1mbold");
        pacer.enqueue(" more");
        assert_eq!(
            pacer.drain().as_deref(),
            Some("\u{1b}[1m more"),
            "the second half of the sentence was painted plain"
        );
    }

    #[test]
    fn a_reset_the_provider_wrote_is_not_reopened() {
        let mut pacer = Pacer::new();
        pacer.enqueue("\u{1b}[1mbold\u{1b}[0m");
        assert_eq!(pacer.drain().as_deref(), Some("\u{1b}[1mbold\u{1b}[0m"));
        pacer.enqueue("plain");
        assert_eq!(pacer.drain().as_deref(), Some("plain"));
    }

    #[test]
    fn the_state_is_a_set_of_slots_rather_than_a_recording_of_the_stream() {
        // A thousand colour changes leave one colour on. This is what keeps the
        // re-open bounded by the alphabet instead of by the answer's length.
        let mut state = SgrState::default();
        for code in 30..=37 {
            state.observe(&format!("\u{1b}[{code}m"));
        }
        for code in 40..=47 {
            state.observe(&format!("\u{1b}[{code}m"));
        }
        assert_eq!(state.reopen(), "\u{1b}[37m\u{1b}[47m");
    }

    #[test]
    fn one_sequence_with_several_parameters_sets_each_of_them() {
        // `CSI 1;31 m` and `CSI 1 m CSI 31 m` are the same instruction, so they
        // have to leave the same state -- otherwise what is re-opened depends
        // on how the provider chose to spell it.
        let mut joined = SgrState::default();
        joined.observe("\u{1b}[1;31m");
        let mut apart = SgrState::default();
        apart.observe("\u{1b}[1m\u{1b}[31m");
        assert_eq!(joined.reopen(), apart.reopen());
        assert_eq!(joined.reopen(), "\u{1b}[1m\u{1b}[31m");
    }

    #[test]
    fn an_extended_colour_keeps_the_parameters_that_belong_to_it() {
        // `38;5;n` and `38;2;r;g;b` are one instruction. Split, the `2` becomes
        // "dim" and the components become colours of their own.
        let mut state = SgrState::default();
        state.observe("\u{1b}[38;2;10;20;30m");
        assert_eq!(state.reopen(), "\u{1b}[38;2;10;20;30m");
        state.observe("\u{1b}[38;5;200m");
        assert_eq!(state.reopen(), "\u{1b}[38;5;200m");
    }

    #[test]
    fn the_off_codes_close_what_their_on_codes_opened() {
        let mut state = SgrState::default();
        state.observe("\u{1b}[1m\u{1b}[4m\u{1b}[31m\u{1b}[41m");
        assert_eq!(state.reopen(), "\u{1b}[1m\u{1b}[4m\u{1b}[31m\u{1b}[41m");
        state.observe("\u{1b}[24m\u{1b}[39m");
        assert_eq!(state.reopen(), "\u{1b}[1m\u{1b}[41m");
        state.observe("\u{1b}[22m\u{1b}[49m");
        assert_eq!(state.reopen(), "");
    }

    #[test]
    fn a_sequence_that_is_not_a_colour_changes_no_attribute() {
        // The whole point of the allowlist being on the *whole* sequence: these
        // share their opening bytes with a colour and none of them is one.
        let mut state = SgrState::default();
        state.observe("\u{1b}[2J\u{1b}[?25l\u{1b}[H\u{1b}]0;title\u{7}");
        assert_eq!(state.reopen(), "");
        assert!(!is_sgr("\u{1b}[?25l"));
        assert!(!is_sgr("\u{1b}[2J"));
        assert!(!is_sgr("\u{1b}]0;title\u{7}"));
        assert!(is_sgr("\u{1b}[38;5;200m"));
        assert!(is_sgr("\u{1b}[1m"));
        assert!(is_sgr("\u{1b}[m"), "a reset is a colour instruction too");
    }

    #[test]
    fn a_row_may_carry_only_the_shapes_the_palette_paints_in() {
        // The render allowlist is the palette's own three shapes, and it is
        // narrower than the SGR grammar above on purpose: an attribute nothing
        // emits is surface nothing tests. Asserted through `colour_at`, because
        // that -- not the predicate -- is what `frame::row_text` and
        // `wrap::width` both ask.
        for painted in [
            "\u{1b}[38;5;240m",
            "\u{1b}[38;5;255m",
            // The Ultra mark's yellow where the terminal takes direct colour
            // (`super::theme::ULTRA_TRUECOLOR`).
            "\u{1b}[38;2;255;204;0m",
            "\u{1b}[0m",
            "\u{1b}[m",
            // Upstream's text vocabulary: the welcome line's brand, the
            // markdown's bold, dim, italic, underline and strike, their
            // closes, and the foreground default.
            "\u{1b}[1m",
            "\u{1b}[1;38;5;255m",
            "\u{1b}[2m",
            "\u{1b}[22m",
            "\u{1b}[3m",
            "\u{1b}[23m",
            "\u{1b}[4m",
            "\u{1b}[24m",
            "\u{1b}[9m",
            "\u{1b}[29m",
            "\u{1b}[39m",
            // Upstream's one-cell caret in a draft it paints itself, spelled
            // as its wire writes it (a reset, then reverse) and closed; and a
            // selection in the composer, the same `7`.
            "\u{1b}[7m",
            "\u{1b}[0;7m",
            "\u{1b}[27m",
            "\u{1b}[1;7m",
            // The file picker's marked row: its background, and the
            // background's close. A theme file's is direct.
            "\u{1b}[48;5;239m",
            "\u{1b}[48;2;78;78;78m",
            "\u{1b}[49m",
            // The terminal's own sixteen, which `off` is made of, and a slot's
            // name, which no terminal sees.
            "\u{1b}[31m",
            "\u{1b}[1;97m",
            "\u{1b}[38;9;7m",
        ] {
            assert_eq!(
                colour_at(painted),
                Some(painted.len()),
                "the palette cannot paint {painted:?}"
            );
        }
        // Every one of these is a well-formed SGR the grammar accepts, and none
        // of them is a shape this crate writes. The first three are the ones
        // with a cost on a shared screen; the rest are well-formed colours in
        // spellings the palette does not use, or one of those hidden inside an
        // otherwise admitted group.
        for refused in [
            "\u{1b}[5m",
            "\u{1b}[8m",
            "\u{1b}[41m",
            "\u{1b}[48;5m",
            "\u{1b}[48;2;1;2m",
            // One of the sixteen as a background, which no theme writes, and
            // a slot's name as one.
            "\u{1b}[101m",
            "\u{1b}[48;9;7m",
            "\u{1b}[38;9m",
            "\u{1b}[38;5:1m",
            "\u{1b}[1;8m",
            "\u{1b}[38;5m",
            "\u{1b}[38;5;m",
            "\u{1b}[38;2;1;2m",
        ] {
            assert!(is_sgr(refused), "{refused:?} is not an SGR at all");
            assert_eq!(
                colour_at(refused),
                None,
                "a row was allowed to carry {refused:?}"
            );
        }
    }

    #[test]
    fn a_sequence_without_its_colours_keeps_the_rest_and_never_becomes_a_reset() {
        // `engine.zig:3946-3984@v0.0.21`, in the shapes a row may carry and the
        // sixteen colours a theme will.
        for (whole, plain) in [
            ("\u{1b}[38;5;255m", ""),
            ("\u{1b}[48;5;239m", ""),
            ("\u{1b}[39m", ""),
            ("\u{1b}[31;102m", ""),
            ("\u{1b}[1;38;5;255m", "\u{1b}[1m"),
            ("\u{1b}[1;38;2;1;2;3;4m", "\u{1b}[1;4m"),
            ("\u{1b}[48;2;9;9;9;3m", "\u{1b}[3m"),
            ("\u{1b}[39;49;22m", "\u{1b}[22m"),
            ("\u{1b}[0;7m", "\u{1b}[0;7m"),
            ("\u{1b}[0m", "\u{1b}[0m"),
            ("\u{1b}[m", "\u{1b}[m"),
        ] {
            assert_eq!(sgr_without_colour(whole), plain, "{whole:?}");
        }
    }

    #[test]
    fn a_bare_csi_m_is_a_reset() {
        let mut state = SgrState::default();
        state.observe("\u{1b}[1m");
        state.observe("\u{1b}[m");
        assert_eq!(state.reopen(), "");
    }

    #[test]
    fn every_shape_of_sequence_is_measured_to_its_own_end() {
        // What "atomically" means, per shape. A length that ran short would cut
        // a sequence; one that ran long would swallow the text after it.
        assert_eq!(escape("\u{1b}[31mrest"), Escape::Complete(5));
        assert_eq!(escape("\u{1b}[?25lrest"), Escape::Complete(6));
        assert_eq!(escape("\u{1b}]0;title\u{7}rest"), Escape::Complete(10));
        assert_eq!(escape("\u{1b}]0;title\u{1b}\\rest"), Escape::Complete(11));
        assert_eq!(escape("\u{1b}(Brest"), Escape::Complete(3));
        assert_eq!(escape("\u{1b}Mrest"), Escape::Complete(2));
        assert_eq!(escape("\u{1b}"), Escape::Incomplete);
        assert_eq!(escape("\u{1b}[31"), Escape::Incomplete);
        assert_eq!(escape("\u{1b}]0;title"), Escape::Incomplete);
        // An `ESC` followed by a control byte is an `ESC` and then that byte.
        assert_eq!(escape("\u{1b}\u{1b}[31m"), Escape::Complete(1));
        assert_eq!(escape("\u{1b}\n"), Escape::Complete(1));
    }

    /// Everything a stream of emissions put on the terminal, a character of
    /// `stream` arriving every `step` milliseconds.
    fn paced(stream: &str, step: u64) -> String {
        let mut pacer = Pacer::new();
        let start = Instant::now();
        let (mut seen, mut now) = (String::new(), 0u64);
        for character in stream.chars() {
            pacer.enqueue(character.encode_utf8(&mut [0; 4]));
            now += step;
            seen.extend(pacer.tick(at(start, now)));
        }
        pacer.finish();
        seen.extend(pacer.tick(at(start, now)));
        assert_eq!(pacer.pending(), 0);
        seen
    }

    /// `text` with every SGR sequence taken out of it, and the sequences.
    fn without_colour(text: &str) -> (String, Vec<String>) {
        let (mut plain, mut colours) = (String::new(), Vec::new());
        let mut rest = text;
        while let Some(at) = rest.find(ESCAPE) {
            let (head, tail) = rest.split_at(at);
            plain.push_str(head);
            let len = match escape(tail) {
                Escape::Complete(len) => len,
                Escape::Incomplete => tail.len(),
            };
            let (sequence, next) = tail.split_at(len);
            if is_sgr(sequence) {
                colours.push(sequence.to_string());
            } else {
                plain.push_str(sequence);
            }
            rest = next;
        }
        plain.push_str(rest);
        (plain, colours)
    }

    #[test]
    fn every_byte_enqueued_is_emitted_once_and_in_order() {
        // Pacing is a delay, not a filter. Ticked at every length from one
        // millisecond to twenty, with the cutting hazards in the stream -- a
        // wide glyph, an OSC string, a two-byte escape -- and no colour, so the
        // emission is the input byte for byte.
        let stream = "alpha \u{c548}\u{b155} \u{1b}]0;t\u{7} \u{1b}(B omega";
        for step in 1..=20u64 {
            assert_eq!(paced(stream, step), stream, "{step} ms ticks changed it");
        }
    }

    #[test]
    fn pacing_a_coloured_answer_adds_re_opens_and_nothing_else() {
        // The one thing an emission is allowed to add. Strip the colour from
        // both sides and the text has to be identical byte for byte -- so no
        // ordinary character is lost, doubled or moved by the re-open -- and
        // every sequence the provider wrote is still there, in order, inside a
        // stream that only ever re-opens what was already on.
        let stream = "plain \u{1b}[1mbold \u{1b}[31mred\u{1b}[0m after";
        let (expected, written) = without_colour(stream);
        for step in 1..=20u64 {
            let seen = paced(stream, step);
            let (plain, colours) = without_colour(&seen);
            assert_eq!(plain, expected, "{step} ms ticks changed the text");
            for sequence in &written {
                assert!(
                    colours.contains(sequence),
                    "{step} ms ticks dropped {sequence:?}"
                );
            }
            for sequence in &colours {
                assert!(
                    written.contains(sequence),
                    "{step} ms ticks invented {sequence:?}"
                );
            }
        }
    }

    #[test]
    fn a_cleared_screen_takes_the_queue_with_it() {
        let mut pacer = Pacer::new();
        pacer.enqueue("\u{1b}[1mfor a screen that is about to be erased");
        pacer.forget();
        assert_eq!(pacer.pending(), 0);
        assert_eq!(pacer.drain(), None);
        pacer.enqueue("after");
        assert_eq!(
            pacer.drain().as_deref(),
            Some("after"),
            "an attribute from the erased screen was re-opened on the new one"
        );
    }
}
