//! Terminal bytes in, typed events out.
//!
//! With `ISIG`, `ICANON` and `IEXTEN` cleared there is no line discipline left
//! to assemble a keystroke: what arrives on standard input is bytes, and a
//! `Ctrl-C`, an arrow key and the letter `a` differ only in what those bytes
//! are. This module is the whole of that translation -- one stage machine, fed
//! **one byte at a time**, writing typed [`Input`] events into the caller's
//! buffer.
//!
//! Three invariants carry the design, and each of them is a bug that a simpler
//! decoder has:
//!
//! * **No event amplification.** A stream of *n* bytes never produces more than
//!   *n* events (`input_action.zig:143-160`), so a paste cannot turn a bounded
//!   read into unbounded work. The per-byte form of that rule -- one byte, at
//!   most one event -- holds everywhere except two documented handbacks, and
//!   both are paid for in advance by bytes that produced nothing: the escape
//!   replay below, and the release of a paste-end prefix that turned out to be
//!   content. The end of a paste is not one byte's event at all: it is said
//!   when its delivery is over ([`Decoder::end_delivery`], below), and the six
//!   bytes of the end marker, which produced nothing, pay for it.
//! * **A bare ESC followed by a control byte emits `Escape` *and* replays the
//!   byte** (`terminal_action_decoder.zig:105-114`). No escape sequence carries
//!   a C0 in that position, so the ESC was the user's Escape key and the byte
//!   after it is its own keystroke; swallowing either loses a keystroke the
//!   user really typed. **`ESC 0x7f`, `ESC CR` and `ESC LF` are the
//!   exceptions**: they are how a terminal spells Alt-Backspace and Alt-Enter,
//!   and they decode as the single [`Action::DeleteWordBackward`] the same key
//!   has in its `CSI u` spelling and the single [`Action::InsertNewline`]
//!   Alt-Enter has in its
//!   `CSI u` spelling (`escape_parser.zig` at `c1db919`, :515-519). Replayed,
//!   either key would be an `Escape` as well -- so two of them would be two
//!   Escapes inside the double-Esc window and would clear the whole composer
//!   ([`super::gesture`]), which is the opposite of what a delete-one-word or a
//!   newline key can have meant -- and the Alt-Enter would submit besides.
//!   **Behind the meta prefix there is no replay**: `ESC ESC` and a control
//!   byte is one [`Action::Ignore`], as upstream's prefixed stage reads it
//!   (below).
//! * **An unknown sequence resolves to [`Action::Ignore`], never to a phantom
//!   `Escape`.** A decoder that gives up on `CSI > 4 ; 2 m` by emitting the ESC
//!   it swallowed cancels whatever `Escape` cancels, on input the user did not
//!   type at all. The discard is bounded ([`MOST_BYTES`]) so a terminal that
//!   never sends a final byte cannot park the decoder forever.
//!
//! A lone ESC is the one genuinely ambiguous byte, because it is both a key and
//! the first byte of every sequence. It resolves only after
//! [`Decoder::ESC_TIMEOUT`] of quiet, which is what [`Decoder::flush`] is for:
//! the loop's turn is [`super::event_loop::TICK`] = 8 ms, so an Escape the user
//! pressed is delivered within a tick of the timeout, and a sequence still
//! arriving is never cut in half by the clock. Only the bare ESC is timed --
//! an unfinished `CSI` waits for its final byte however long the terminal
//! takes, because a `CSI` split across two reads is an ordinary arrow key under
//! load.
//!
//! # The meta prefix
//!
//! **A second ESC before the first has gone quiet is upstream's meta prefix**
//! (`escape_parser.zig:552-555`; `terminal_action_decoder.zig:42-44`,
//! `:186-192@481104fd`): no event, the clock started again, and the sequence behind it
//! read as that key with Alt -- `ESC ESC [ A` a paragraph up, `ESC ESC [ C` a
//! word right, `ESC ESC [ 1 ; 5 H` the plain Home, since Alt's row has none
//! ([`prefixed`], [`kitty_key`] for a key report). With nothing behind it the
//! pair is **two** Escapes, as fx delivers it, in two steps: its theme
//! monitor, started at every launch, holds the first ESC and hands the second
//! to the key decoder at once (`theme_monitor.zig:82-93`;
//! `app_bootstrap_runtime.zig:481-483`), whose stage resolves it as one
//! Escape 30 ms later (`main.zig:187`); the held one follows on its own after
//! its 75 ms (`theme_monitor.zig:7`, `:150-164`) -- the same two a person's presses a quiet
//! apart are, the gesture's two taps ([`super::gesture`]). Nothing here reads
//! which read a byte came off: the quiet alone tells a prefix from a press.
//!
//! **The pair's stage is fx's; a lone ESC's hold is not.** fx's decoder
//! resolves a pair's stage 30 ms after its second ESC, at the first loop
//! turn whose clock read comes after that (`loopCollectFacts`, `main.zig:2846`,
//! `:2975-2982`) -- a turn every 8 ms of quiet, or 1 ms while focused work
//! is on (`main.zig:174`, `:189-207`, `:1115-1123`) -- while its monitor keeps
//! the first. Copied: 30 ms ([`Decoder::PAIR_TIMEOUT`]) after `ESC ESC`
//! with nothing behind it, one Escape, and the pair is one lone ESC from then
//! on, its clock still the second ESC's as fx's monitor restarts its hold
//! there (`theme_monitor.zig:85-88`). That lone ESC -- and every lone ESC --
//! resolves after xfx's one quiet, [`Decoder::ESC_TIMEOUT`], 50 ms, where fx's
//! monitor holds it 75 ms and its decoder 30 ms more; that is
//! ESC-MONITOR-TIMING's (`docs/parity.md`). With `t` the time since the first
//! byte (pinned in `the_pair_resolves_at_fxs_30_ms_and_a_lone_esc_at_xfxs_50`
//! and `the_pairs_stage_is_30_ms_from_the_second_esc_and_keeps_one_esc`):
//!
//! | schedule | fx | xfx |
//! |---|---|---|
//! | `ESC ESC [ A` in one burst, or `[ A` under 30 ms after the pair | `paragraph_up` | `ParagraphUp` |
//! | `ESC ESC`, then `[ A` at 40 ms | Escape, Up | Escape, Up |
//! | `ESC ESC`, then Ctrl-C at 40 ms | Escape, Escape, Cancel | Escape, Escape, Cancel |
//! | `ESC ESC` and nothing more | Escape, Escape | Escape (30 ms), Escape (50 ms) |
//! | `ESC`, then `ESC [ A` at 60 ms | `paragraph_up` | Escape, Up |
//! | `ESC`, then CR at 60 ms | Alt-Enter (`insert_newline`) | Escape, Submit |
//!
//! The last two rows rest on the monitor's 75 ms alone, read from fx's
//! source, and are ESC-MONITOR-TIMING's to copy; the base read them as xfx
//! does. The 40 ms rows also need one of fx's loop turns to read its clock
//! between 30 and 40 ms. Its poll waits at most 8 ms, so what can push that
//! read past 40 ms is more than about 2 ms of the same turn's work after
//! the clock read (`main.zig:2975`) and before the poll (`event_loop.zig:92`):
//! the worker's and the pacer's ticks (`main.zig:2983-2989`) or collected
//! bytes (`event_loop.zig:83-86`) -- inferred from the code, not measured.
//!
//! A report behind the prefix -- any `OSC`, the background notification --
//! gives the first ESC back as the Escape key it was. fx's monitor keeps
//! only an `OSC 11` reply, the two notifications and a primary device
//! attributes reply (`theme_monitor.zig:96-146`), and hands the decoder a lone
//! ESC for those; any other `OSC` behind the prefix reaches fx's decoder as
//! `ESC ESC ]`, `.ignore`, and its body as text. A primary device attributes
//! reply, which xfx never asks for, is one `Ignore` here, the Escape with it.
//!
//! # The control policy
//!
//! **No C0 byte and no control scalar ever leaves here as [`Input::Text`].** A
//! control that reaches the composer reaches the transcript on submit, and a
//! transcript row is written to the terminal as it stands: an `ESC [ 2 J` typed
//! into the band would be *obeyed* rather than shown
//! ([`super::frame::row_text`] strips CR and LF and nothing else). So the table
//! below is closed -- a C0 byte is a **binding** or it is [`Action::Ignore`],
//! and never text. `0x09` is the one worth naming: it is [`Action::Tab`], a
//! binding the approval panel walks its choices with
//! ([`super::approval::Panel`]) and the composer has none for, rather than the
//! tab character it would otherwise become. Naming it changes nothing about the
//! policy -- what the policy forbids is a control reaching the composer as
//! *text*, and an action never does. The same rule covers the C1 range, which
//! arrives as perfectly valid UTF-8: `U+0085` and `U+009B` are control scalars
//! and are ignored, not typed.
//!
//! That is the first half of the policy the ledger records. The second half is
//! an allowlist at the render layer, and it belongs there rather than here,
//! because the sequences it admits are written *by* the session into a
//! transcript row and never arrive through this door at all.
//!
//! # Paste is data, not keys
//!
//! Between `CSI 200 ~` and `CSI 201 ~` every byte is content
//! (`terminal_action_decoder.zig:38-40`): it comes out as [`Input::PasteByte`]
//! and *nothing* in a paste is decoded, so a pasted `Ctrl-C` cannot cancel a
//! turn and a pasted `ESC [ A` cannot move the caret. The contract that goes
//! with that is the consumer's, and it is not optional: **a `PasteByte` is an
//! uninterpreted byte, so whatever turns a run of them into text is what must
//! refuse the controls.** What this module guarantees is only that the byte
//! arrives as `PasteByte(0x1b)` rather than as `Action::Escape` -- data, not a
//! key -- and that the guarantee holds for every byte between the markers.
//!
//! Both markers are recognized by the **exact bytes** of their parameters
//! rather than by a number those bytes parse to. The end marker has to be
//! matched byte by byte anyway -- it arrives one byte at a time -- so a start
//! marker matched loosely would be a start no end could pair with: `CSI 0200 ~`
//! and `CSI 200 ; 1 ~` parse as 200 and open a paste that only the exact
//! `CSI 201 ~` closes, which latches the session into paste mode on a stream
//! the terminal never framed. `csi` therefore compares the markers' raw
//! parameter bytes before any number is read; the tilde keys after them read
//! upstream's numbers, under which `CSI 0200 ~` is 200, no key, as upstream
//! reads it too.
//!
//! The end marker is matched byte by byte, so its prefix has to be held back:
//! typing `ESC`, `[`, `2` into the composer as they arrive would be wrong when
//! the `0 1 ~` follows. A prefix that breaks was content after all and is
//! released, in order, ahead of the byte that broke it. At most five bytes are
//! ever held, and a paste the terminal abandons without an end marker keeps
//! them -- a bounded loss inside a stream that is already malformed, and the
//! alternative, releasing them on a timer, breaks every paste whose marker
//! lands across two reads.
//!
//! # A paste ends with its delivery
//!
//! **Input behind a paste's end marker in the same delivery belongs to the
//! clipboard.** An adjacent start marker joins another block. No suffix
//! is read as keys. A
//! *delivery* is everything the terminal had written by the time the loop
//! found nothing more to read -- one read or many, since a read takes at most
//! `super::event_loop::BURST_BYTES`, and across the 32-read cap of one turn --
//! which is upstream's delivery epoch: it settles a paste only once a
//! readiness check finds the input drained (`event_loop.zig:94-119
//! @481104fd`). Every byte behind the marker in that window is taken for the
//! clipboard's, **whatever its origin** -- readiness cannot tell a byte a
//! person typed from one the terminal is still writing -- because a clipboard
//! that carries `ESC [ 201 ~` followed by a newline would otherwise submit the
//! composer as if the newline were typed.
//!
//! # And stays quarantined until the input is quiet
//!
//! **Past fx, for security.** A delivery is the terminal's, not the
//! clipboard's: a paste longer than the pty's input queue (1 022 bytes on
//! macOS) arrives as the terminal refills it, so a check can find the queue
//! empty between two of its writes, and fx settles there and reads the rest
//! of the clipboard as keys -- the PASTE-GAP receipt measured the paste's own
//! newline submitting it, through tmux in every run from 4 KiB up. So once
//! a paste is settled, every byte that follows it is still counted and nothing
//! else ([`Decoder::end_delivery`]'s quarantine) **until the input has been
//! quiet for [`Decoder::PASTE_QUIET`]**: two checks that found nothing, that
//! far apart, with nothing read between them. That is a fact about the queue
//! rather than the clock -- a loop that stalls between two reads of a paste
//! still reads it as one -- and a terminal that pauses that long inside one
//! paste ends the quarantine there, as fx's delivery ends at any pause.
//!
//! **What it costs.** The window is about `PASTE_QUIET` plus a turn of the loop
//! (`super::event_loop::TICK`) plus that turn's own work, counted from when
//! xfx reads the paste's last byte, and **every byte dropped in it starts it
//! again**. Input inside it is dropped whoever typed it, fast legitimate input
//! included, and the paste's warning says so; input that keeps arriving is
//! said again once a second ([`Decoder::PASTE_REPEAT`]) in xfx's own words,
//! which say what holds it ([`Hold`]): the input until it stops, or, while a
//! paste behind the end marker is open or a marker is read past its first
//! byte, that open paste or sequence -- its cause, and no release point. Once
//! a repeat has named a hold, a change in what holds it is said too, even
//! with nothing dropped; at a check that finds nothing and at a turn's read
//! cap alike ([`Decoder::still`]). On the review plane the sentence is the
//! status row, which the shell takes down at the end of the turn once it no
//! longer names what holds the quarantine ([`Decoder::named_hold`]). Nothing
//! is ever decoded on a timer (`docs/parity.md`, the `full-screen TUI` row).
//!
//! **A paste is still a paste.** The one sequence the quarantine reads is a
//! paste's start marker, matched exactly (`ESC [ 200 ~`): it begins a paste
//! there, as fx and the base decode that marker after any gap, so a second
//! paste made soon after the first is kept and its newlines are content. Its
//! bytes are a paste's -- inside it only the end marker is read, so another
//! start marker is content, not a frame within a frame -- and its end marker
//! settles it and starts a quarantine of its own. Without an end marker,
//! an explicit owner check can discard a composer or sign-in paste after
//! 1000 ms of inactivity. A prompt that can answer a decision never expires.
//!
//! **An immediately adjacent start marker continues the same paste.** This
//! includes markers split over reads and interrupted by an empty check
//! (fx v0.0.20 paste_framing.zig). A partial marker times out after 1000 ms,
//! retaining the complete text and counting the suffix. Its prefix then
//! stays under quarantine until a mismatch or a completed frame's end,
//! including when a lone ESC was the only byte after the marker. Any
//! intervening byte disqualifies a second block. We follow a rejected block through
//! quarantine to its own end marker, so a gap never turns its tail into keys.
//! Nor does any quiet end the quarantine while a marker is
//! read past its first byte, or the rest of the marker would be typed and the
//! paste after it read as keys: `ESC [` and the bytes after it hold it until
//! the sequence is finished or broken, however many bytes that takes -- a
//! byte that continues it (`2` after `ESC [`) keeps it held -- and the byte
//! that breaks it is dropped with it. A lone ESC is not held so: once the
//! input has been quiet it was the Escape key, as the stage machine resolves
//! one after [`Decoder::ESC_TIMEOUT`], and it is dropped and the quiet ends
//! the quarantine -- so pressing Escape, and only Escape, in the window does
//! not keep the input held.
//!
//! **What that gives up**, named: a queue-empty gap of `PASTE_QUIET` right
//! after an ESC ends the quarantine, and what the terminal writes after the
//! gap is keys. If the gap falls inside the terminal's own end marker, its
//! tail `[201~` is typed, and its `2` answers **Always** at an approval with
//! no draft open; a second paste's start marker split there is read as keys,
//! its newline a Submit
//! (`what_option_a_gives_up_a_lone_escape_then_a_gap_then_a_marker_s_tail_is_keys`).
//! It is the same class as the residual above -- a terminal pausing for
//! `PASTE_QUIET` inside one paste -- and a clipboard cannot make the gap.
//!
//! So the marker does not end the paste by itself. Once it has matched, every
//! further byte is counted and **nothing else is done with it** -- not decoded,
//! not a key, not a second marker, not a new paste's start -- until the caller
//! says the delivery is over ([`Decoder::end_delivery`]). Then the paste
//! stands, whatever followed it, and the caller learns how many bytes did
//! ([`Delivery::Pasted`], which is [`Action::PasteEnd`]; fx v0.0.16's
//! `Settlement.finish{dropped_suffix_bytes}`, `paste_framing.zig:58-68,
//! 102-107,159-165@481104fd`). What it says about those bytes, and to which
//! surface, is the caller's (`input_paste_runtime.zig:168-198`). A marker
//! split across two reads is not input behind the marker -- it is the marker
//! -- and a key once the quarantine is over is a key.
//!
//! fx c1db919 refused the whole paste instead (`Settlement.reject`); v0.0.16
//! keeps it (9e0eab41), and so does this.
//!
//! # Feeding it
//!
//! [`Decoder::feed`] takes the bytes in arrival order and no others. The launch
//! probe's [`super::probe::CursorProbe::take_deferred`] bytes were typed on a
//! terminal that was already raw and no second read will produce them, so they
//! are the loop's *first* bytes: they go through `feed`, in order, before the
//! first wait, exactly as bytes read afterwards do. Wiring that is the caller's
//! -- the task that routes input into the editor owns `event_loop::run` and the
//! decoder it lives in -- and this module's half of the obligation is that
//! `feed` is a byte-at-a-time sink with no notion of which read a byte came
//! off. The caller has two things to get right: the order, and **when a
//! delivery is over**, which only the loop's readiness check knows.

use std::time::{Duration, Instant};

use super::resized::Said;

/// What a keystroke means to the composer and the session.
///
/// One flat vocabulary rather than a key plus modifiers: the decoder is the
/// only thing that knows `ESC [ 1 ; 5 C` from `ESC [ C`, and an editor that had
/// to re-derive "this one is a word move" would be a second place for the two
/// spellings to disagree.
// Task 9's editor is the first consumer of these.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Left,
    Right,
    /// Left as upstream's composer move rather than its cursor key: Shift-Left
    /// (`CSI 1;2 D` and the kitty keypad Left with Shift held, but not Ctrl or
    /// Alt, which are [`Action::WordLeft`], nor Super, which is
    /// [`Action::LineStart`]), Ctrl-B, and kitty's Ctrl-Shift-b
    /// (`character_left` extending a selection, `escape_parser.zig:239
    /// @481104fd`, the selection dropped).
    ///
    /// Upstream decodes the arrows to `composerMove` (`modifiedArrowAction`,
    /// `escape_parser.zig:73-108@481104fd`) and keeps Ctrl-B a raw byte
    /// (`shortcuts.zig:15`); its approval's choice moves on `.cursor_left`
    /// alone and leaves both where they are, while an amendment takes them as
    /// the caret's move (`input_approval_runtime.zig:79-128`,
    /// `src/ui/input/runtime.zig:75-108`). Its full transcript does not bind
    /// a composer move or the byte, and they go on to the composer behind it
    /// (`keyForAction`, `keyForByte`, `input_full_transcript_runtime.zig:147-178`);
    /// its question's choice leaves them alone and its field takes them as
    /// the step (`src/ui/input/runtime.zig:155-209`). Those three xfx surfaces
    /// read this as it came; the shell folds it back to [`Action::Left`] for
    /// the menus and the composer (`super::shell::Shell`'s `folded`).
    ComposerLeft,
    /// Right as a composer move: Shift-Right, Ctrl-F and kitty's Ctrl-Shift-f,
    /// the mirror of [`Action::ComposerLeft`].
    ComposerRight,
    Up,
    Down,
    /// Up and Down with Ctrl held and neither Alt, Shift nor Super:
    /// `CSI 1;<mask> A/B`, kitty's arrow reports and the kitty keypad arrows.
    ///
    /// Upstream decodes them to a composer move, `visual_up`
    /// (`modifiedArrowAction`, `escape_parser.zig:90-94@481104fd`), which an
    /// approval's choice and its amendment both leave alone
    /// (`input_approval_runtime.zig:79-128`, `src/ui/input/runtime.zig:75-96`),
    /// and so do its question's choice and field (`:155-197`), a compact menu
    /// (`app_input_runtime.zig:2259-2263`) and its full transcript, which
    /// leaves it to the composer behind it (`keyForAction`,
    /// `input_full_transcript_runtime.zig:156-178`). To the pickers and the
    /// composer it is the plain arrow, history included
    /// (`routeComposerVertical`, `input_completion_runtime.zig:215-291`).
    ComposerUp,
    /// Down as a composer move, the mirror of [`Action::ComposerUp`].
    ComposerDown,
    /// Up with Alt held and not Super, with Shift or Ctrl or neither:
    /// upstream's `paragraph_up` (`escape_parser.zig:83-85@481104fd`), the
    /// caret to the start of its paragraph, or of the one before from there
    /// (`previousParagraphStart`, `text_boundaries.zig:104-130`), and nothing
    /// else -- no picker move, no edge, no history (`routeComposerShortcutAction`,
    /// `app_input_runtime.zig:298-309`). Every surface that leaves
    /// [`Action::ComposerUp`] alone leaves this alone too.
    ParagraphUp,
    /// Down with Alt held: `paragraph_down`, the next paragraph's start or the
    /// draft's end (`nextParagraphStart`, `text_boundaries.zig:132-147`).
    ParagraphDown,
    /// Up with Super held, whatever else is, and Home with Super held or with
    /// Ctrl and not Alt: upstream's `draft_start` (`escape_parser.zig:74-75`,
    /// `:79`, `:95@481104fd`; Super's arm is first, so Super wins over Alt,
    /// Ctrl and Shift, and Alt's arm has no Home, so Home with Alt and without
    /// Super is the plain key, `:83-89`, `:166`). The tilde Home with Ctrl in
    /// its field is the same move (`:699-703`).
    ///
    /// In an approval's amendment it takes the caret to the draft's start
    /// (`.cursor_home`, `src/ui/input/runtime.zig:82`; `cursorHome`,
    /// `approval_amendment.zig:84-87`); at its choice it does nothing. A
    /// question's field takes it to the answer's start, as Home, and its
    /// choice does nothing (`src/ui/input/runtime.zig:162`, `:184-189`); the
    /// full transcript leaves it to the composer behind it, Shift or not. No
    /// menu reads it, and the composer goes to the draft's start and no
    /// further (`horizontal_navigation.zig:29`, `app_input_runtime.zig:298-309`).
    /// `shifted` is whether Shift was held too, which no xfx surface reads
    /// (the selection it would extend is dropped).
    DraftStart {
        shifted: bool,
    },
    /// Down with Super held, and End with Super or Ctrl: upstream's
    /// `draft_end` (`escape_parser.zig:76`, `:80`, `:96`, `:704-707`), the
    /// caret to the draft's end in an amendment (`.cursor_end`,
    /// `src/ui/input/runtime.zig:83`; `cursorEnd`, `approval_amendment.zig:89-92`),
    /// the mirror of [`Action::DraftStart`].
    DraftEnd {
        shifted: bool,
    },
    /// Left with Super held, whatever else is, Home with Shift held and none
    /// of Super, Alt and Ctrl, and kitty's Ctrl-Shift-a: upstream's
    /// `line_start` (`escape_parser.zig:78`, `:104`, `:238@481104fd`). The
    /// tilde Home with any modifier but Ctrl is the same move, Super included
    /// (`:699-703`).
    ///
    /// To every surface the bare Home's move, as upstream's: its `.home` is
    /// `line_start` to the composer (`fromEscapeAction`, `shortcuts.zig:51`),
    /// both take the one arm there (`app_input_runtime.zig:298-309`, `.home`
    /// being `unreachable` past it, `:1025`), and no surface reads `.home`
    /// apart from the move -- the full transcript binds neither
    /// (`input_full_transcript_runtime.zig:156-178`), a question's field and
    /// an approval's amendment read the move's kind (`src/ui/input/runtime.zig:82`,
    /// `:162`) and their choices neither, and a compact menu and the settings
    /// menu act on the plain arrows only (`app_input_runtime.zig:984-992`,
    /// `:2228-2263`). So the question reads it as Home, and the shell folds it
    /// to [`Action::Home`] for the menus and the composer
    /// (`super::shell::Shell`'s `folded`), after the full transcript and the
    /// approval have read it. `shifted` is whether Shift was held, which no
    /// xfx surface reads (COMPOSER-SELECTION-EXTEND).
    LineStart {
        shifted: bool,
    },
    /// Right with Super held, End with Shift alone and kitty's Ctrl-Shift-e:
    /// upstream's `line_end` (`escape_parser.zig:77`, `:105`, `:240`,
    /// `:704-707`), the mirror of
    /// [`Action::LineStart`], folded to [`Action::End`].
    LineEnd {
        shifted: bool,
    },
    /// Up and Down with Shift held, with Ctrl or without, and neither Super
    /// nor Alt: `CSI 1;<mask> A/B` and the kitty arrow reports with a mask that
    /// has Shift in it (Shift with Alt is [`Action::ParagraphUp`]).
    ///
    /// Upstream reads them as `visual_up` extending a selection, which only a
    /// question gives a meaning of its own -- the choice above or below, at a
    /// choice and from its freeform field, where the plain arrows walk the
    /// field's rows (`src/ui/input/runtime.zig:184-189@481104fd`,
    /// `input_question_runtime.zig:149-178`). An approval leaves them alone, at
    /// its choice and in its amendment (`visual_up` is no draft key,
    /// `src/ui/input/runtime.zig:86@481104fd`), and the full transcript
    /// leaves them to the composer behind it, and a compact menu reads them as
    /// nothing (`app_input_runtime.zig:2259-2263`). The pickers read them as
    /// the arrows; the composer moves one row and stops at the draft's first
    /// and last row, with no edge and no history
    /// (`input_completion_runtime.zig:262-270`).
    SelectUp,
    SelectDown,
    Home,
    End,
    WordLeft,
    /// Alt-b, in each of its spellings: `ESC b`, kitty's `CSI 98;3u` and
    /// xterm's `CSI 27;3;98~`.
    ///
    /// Upstream decodes these to its own `.word_left` action, and the
    /// modified arrows -- Ctrl-Left, Alt-Left -- to a composer move instead
    /// (`escape_parser.zig:83-92`, `:243-246`, `:528-533@481104fd`). Two of its
    /// surfaces tell the two apart: at a question's choice `.word_left` is the
    /// previous question, as Left is, and the arrows do nothing
    /// (`input_question_runtime.zig:190-199@481104fd`); at an approval's choice
    /// it is the previous choice, as Left is (`input_approval_runtime.zig:90-100
    /// @481104fd`). Those are the two xfx surfaces that read it. Everywhere
    /// else this is [`Action::WordLeft`]: the shell folds it back before the
    /// menus and the composer read the event (`super::shell::Shell`'s
    /// `folded`), as it does [`Action::SelectUp`].
    AltB,
    WordRight,
    /// Alt-f, in each of its spellings: `ESC f`, kitty's `CSI 102;3u` and
    /// xterm's `CSI 27;3;102~` -- upstream's `.word_right`
    /// (`escape_parser.zig:247-250`, `:534-539@481104fd`), the mirror of
    /// [`Action::AltB`]. An approval's choice reads it as the next choice, as
    /// Right is (`input_approval_runtime.zig:101-110`); Ctrl-Right and
    /// Alt-Right are a composer move it leaves alone. A question binds the two
    /// alike, nothing at a choice and the word move in its field
    /// (`input_question_runtime.zig:196-199`), and the full transcript neither;
    /// the shell folds this to [`Action::WordRight`] for the menus and the
    /// composer (`super::shell::Shell`'s `folded`).
    AltF,
    Backspace,
    Delete,
    DeleteWordLeft,
    /// Ctrl/Alt+Backspace deletes to the preceding word start. Motion and
    /// deletion share macOS word edges, including apostrophes inside words.
    /// C-w ([`Action::DeleteWordLeft`]) still kills a whitespace token.
    DeleteWordBackward,
    /// Alt-d or Ctrl/Alt+Delete deletes through the next word's end.
    /// Separators after that word stay in the draft.
    DeleteWordRight,
    KillToEnd,
    KillToStart,
    Submit,
    InsertNewline,
    /// `C-j` (`0x0a`): a newline in the composer, exactly as
    /// [`Action::InsertNewline`] -- and the next row of a menu while one is up
    /// (`routePickerControlByte`, `app_input_runtime.zig:1093-1108@481104fd`).
    /// It answers no question: only Enter does (fx c7bd101f67).
    ///
    /// Named for the key rather than folded into `InsertNewline`, because
    /// upstream binds the menu move to the **byte**: Alt-Enter and Shift-Enter
    /// are newlines everywhere, and only the key that is `0x0a` walks a menu.
    ControlJ,
    /// `C-k` (`0x0b`): [`Action::KillToEnd`] in the composer, and the row
    /// above in a menu while one is up -- the other half of `ControlJ`, for the
    /// same reason (Super-Delete kills to the end and walks no menu).
    ControlK,
    /// Page Up: `CSI 5 ~` and kitty's keypad Page Up, with no modifier held
    /// (`.page_up`, `escape_parser.zig:172`, `:632`, `:715@481104fd`); held
    /// with one it is [`Action::ComposerPageUp`].
    ///
    /// One key, routed by the surface it lands on: the full transcript pages
    /// itself (`keyForAction`, `input_full_transcript_runtime.zig:156-179`),
    /// a menu moves its mark a page of the composer's row cap, and the
    /// composer moves the caret that far (`routeComposerVertical` with `page`,
    /// `input_completion_runtime.zig:209-262`) -- never a history step.
    PageUp,
    /// Page Down, the mirror of [`Action::PageUp`].
    PageDown,
    /// A page key held with a modifier: upstream's composer move to a page
    /// (`composerMove(.page_up, modifiers)`, `escape_parser.zig:708`, and the
    /// keypad's `pageKeyAction`, `:169-173@481104fd`), not its `.page_up`.
    ///
    /// The full transcript is the one surface that tells the two apart: it
    /// pages on the bare key alone (`keyForAction`,
    /// `input_full_transcript_runtime.zig:156-178@481104fd`), and this goes on
    /// to the composer behind it. Everywhere else the two are one move --
    /// upstream gives the bare key the same composer move
    /// (`shortcuts.zig:53-54`) -- so the shell folds this back to
    /// [`Action::PageUp`] once the full transcript, the question and the
    /// approval have read the event (`super::shell::Shell`'s `folded`). Shift's
    /// selection extension is dropped, as the arrows drop it ([`cursor`]).
    ComposerPageUp,
    /// Page Down held with a modifier, the mirror of [`Action::ComposerPageUp`].
    ComposerPageDown,
    /// The tab key. Bound by the approval panel, where it cycles the marked
    /// choice, and by the slash completion menu, where it takes the marked
    /// command (`super::picker`). With neither of those up it still does
    /// nothing: the composer has no completion of its own for it to drive, and
    /// a tab typed at a bare prompt is a keystroke this session has no binding
    /// for rather than a character.
    Tab,
    /// Shift-Tab: `CSI Z`, `CSI 1;<modifiers> Z`, and kitty's `CSI 9;2u`.
    ///
    /// Upstream decodes all three to one action, `toggle_permission_mode`
    /// (`escape_parser.zig` at `c1db919`, :254, :569, :723-725), and lets an
    /// open catalog have it first: the `/help` catalog's previous tab
    /// (`app_input_runtime.zig:1175-1177`, `super::help_menu`). Named for the
    /// key rather than for that fallback because xfx has no permission-mode
    /// toggle -- with no catalog up it does nothing, as [`Action::Tab`] does.
    BackTab,
    /// `C-p` (`0x10`, and kitty's Ctrl+P): the model catalog at the composer
    /// (`open_model_catalog`, `escape_parser.zig` at `c1db919`, :271), and
    /// a review walked back on a permission question's review plane.
    ///
    /// Named for the key, as [`Action::ControlJ`] is, because what it does is
    /// the surface's to say. It is **not** the recall any more (ssot
    /// divergence 8): the line before this one is the `Up` arrow's, at the
    /// first row of the draft. At an approval's choice and in its amendment
    /// it does nothing: upstream decodes it as `.open_model_catalog`
    /// (`escape_parser.zig:268-274@481104fd`), which its question's switch
    /// leaves to `else => {}` (`input_approval_runtime.zig:128`;
    /// `super::shell::Shell`'s `decide`).
    ControlP,
    /// The line after it, and the draft the walk began from once there are no
    /// more. `C-n`, and `Down` at the last row. A review walked on at a
    /// permission question's review plane, and nothing at its choice or in
    /// its amendment, where upstream's question reads no action from the raw
    /// byte (`approvalActionFromRawByte`, `src/ui/input/runtime.zig:103-108
    /// @481104fd`).
    HistoryNext,
    /// Take the last edit back. `C-_` (`0x1f`), and Super+Z on a terminal that
    /// speaks either of the two CSI-u families (`shortcuts.zig:23-24`,
    /// `escape_parser.zig:122-123`).
    Undo,
    /// Put it back again.
    ///
    /// **No control byte**, and none may be invented: `shortcuts.zig`'s control
    /// table has no redo arm, so the only spellings are the two Super+Shift+Z
    /// sequences (`runtime.zig:3018,3025`). `C-z` (`0x1a`) is not this key --
    /// upstream binds nothing to it and neither does this decoder.
    Redo,
    /// The full transcript: open it, or close it again. `C-o` (`0x0f`), and
    /// kitty's Ctrl+O report (`escape_parser.zig` at `c1db919`, :111-114,
    /// :270).
    ToggleTranscript,
    /// Insert what was last killed. `C-y` (`0x19`, `shortcuts.zig:84-85`).
    Yank,
    /// Attach the clipboard's image at the caret. `C-v` (`0x16`), as
    /// upstream's composer binds it (`app_input_runtime.zig:1561-1567`, at
    /// `c1db919`): the same read `/paste` makes.
    PasteImage,
    /// Select the whole draft: Super+A on a terminal that reports Super
    /// (`select_all`, `escape_parser.zig` at `c1db919`, :223-225).
    SelectAll,
    /// Put the selection on the clipboard: Super+C (`copy_selection`,
    /// :226-228).
    CopySelection,
    /// Put the selection on the clipboard and take it out of the draft:
    /// Super+X (`cut_selection`, :229-231).
    CutSelection,
    Escape,
    Cancel,
    Eof,
    Redraw,
    PasteStart,
    /// A paste that stands. Not the end marker's own event: a paste's end is
    /// said when its delivery is over ([`Decoder::end_delivery`]), whatever
    /// followed the marker in it -- what did is counted, never an event.
    PasteEnd,
    /// Something well-formed that means nothing here.
    ///
    /// An event rather than silence, because "the terminal sent a sequence this
    /// session has no binding for" and "the terminal sent nothing" are
    /// different facts, and only the first one accounts for the bytes that were
    /// read.
    Ignore,
}

/// One decoded event.
// Task 9's editor is the first consumer.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Input {
    /// A character the user typed. Never a control scalar -- see the module's
    /// control policy.
    Text(char),
    Action(Action),
    /// One uninterpreted byte from between the bracketed-paste markers.
    PasteByte(u8),
    /// The terminal saying which way round its background is now
    /// ([`super::theme::notification`]).
    ///
    /// **Not a key, and that is the whole of why it is a variant rather than an
    /// [`Action`].** Nobody typed it: it arrives because mode 2031 was set
    /// ([`super::term::MODE_SET`]) or because the session asked
    /// ([`super::theme::MODE_QUERY`]), and what it asks for is a repaint rather
    /// than an edit. Routed as an action it would have to be given a meaning at
    /// every surface that binds keys -- and swallowed at the two that swallow
    /// everything they do not bind, which is precisely where a live theme
    /// change would stop working.
    Report(super::theme::Mode),
    /// The terminal saying where its cursor is, once it was asked
    /// ([`Decoder::expect_cursor`]).
    Cursor(super::resized::Said),
}

/// A terminal key before its built-in binding is applied. A printable key is
/// always graphic ASCII and is lowercased. Function keys are F1 through F12.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Char(u8),
    Enter,
    Tab,
    Backspace,
    Space,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Function(u8),
}

/// The physical chord, including modifiers lost by the fallback editor action.
/// Reserved keys are still reported. The shortcut loader and dispatcher are
/// responsible for refusing to rebind them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Chord {
    pub(crate) key: Key,
    pub(crate) ctrl: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
    pub(crate) super_key: bool,
}

impl Chord {
    fn new(key: Key, mask: u8, meta: bool) -> Option<Self> {
        // Caps/Num Lock are state. Hyper/Meta and a double ESC are ambiguous.
        if meta || mask & 0x30 != 0 {
            return None;
        }
        if matches!(
            key,
            Key::Char(_) | Key::Enter | Key::Tab | Key::Backspace | Key::Space
        ) && mask & (CTRL | ALT | SUPER) == 0
        {
            return None;
        }
        Some(Self {
            key,
            ctrl: mask & CTRL != 0,
            alt: mask & ALT != 0,
            shift: mask & SHIFT != 0,
            super_key: mask & SUPER != 0,
        })
    }

    fn control(byte: u8) -> Option<Self> {
        match byte {
            // Backspace, Tab, LF and CR may each have come from a different key.
            8 | 9 | 10 | 13 => None,
            1..=26 => Self::new(Key::Char(b'a' - 1 + byte), CTRL, false),
            _ => None,
        }
    }

    fn kitty(code: u32, mask: u8, meta: bool) -> Option<Self> {
        let key = match u8::try_from(code).ok()? {
            13 => Key::Enter,
            9 => Key::Tab,
            127 => Key::Backspace,
            b' ' => Key::Space,
            byte if byte.is_ascii_graphic() => Key::Char(byte.to_ascii_lowercase()),
            _ => return None,
        };
        Self::new(key, mask, meta)
    }

    fn navigation(letter: u8, mask: u8, meta: bool) -> Option<Self> {
        let key = match letter {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'H' => Key::Home,
            b'F' => Key::End,
            _ => return None,
        };
        Self::new(key, mask, meta)
    }

    fn tilde(code: u16, mask: u16, meta: bool) -> Option<Self> {
        let key = match code {
            1 | 7 => Key::Home,
            3 => Key::Delete,
            4 | 8 => Key::End,
            5 => Key::PageUp,
            6 => Key::PageDown,
            11..=15 => Key::Function(u8::try_from(code - 10).ok()?),
            17..=21 => Key::Function(u8::try_from(code - 11).ok()?),
            23..=24 => Key::Function(u8::try_from(code - 12).ok()?),
            _ => return None,
        };
        Self::new(key, mask.to_le_bytes()[0], meta)
    }
}

/// Shell features are separate from editing actions: a modal must never
/// interpret a profile shortcut or effort cycle as an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeatureAction {
    CycleEffort,
}

/// Metadata for the **last** event appended by this byte only. Earlier events
/// can be a replayed Escape or a rejected sequence. No extra input events are
/// emitted for shortcuts, so the original one-event-per-key bound still holds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyReport {
    pub(crate) chord: Option<Chord>,
    pub(crate) action: Option<FeatureAction>,
}

impl KeyReport {
    fn from_chord(chord: Option<Chord>) -> Self {
        let action = match chord {
            Some(Chord {
                key: Key::Char(b't'),
                ctrl: true,
                alt: false,
                shift: false,
                super_key: false,
            }) => Some(FeatureAction::CycleEffort),
            _ => None,
        };
        Self { chord, action }
    }
}

/// The longest a sequence may be before the decoder stops trying to understand
/// it (`escape_parser.zig:37,234-278`).
///
/// A bound rather than a buffer that grows: every sequence this session reads
/// fits in a handful of bytes, and a terminal emitting more than this is
/// emitting something else. What matters as much is that the giving-up path is
/// bounded *too*, so the bytes after it are keystrokes again rather than input
/// the decoder eats for as long as it keeps arriving.
const MOST_BYTES: usize = 32;

/// The same bound for a **string** sequence, which is a different shape and
/// therefore a different number.
///
/// An `OSC` carries text rather than a handful of parameters, and the longest
/// one a terminal volunteers is a clipboard report (`OSC 52`), whose body is
/// base64 of a selection somebody made. A bound sized like [`MOST_BYTES`] would
/// turn containment into a leak -- the head of the report would be swallowed
/// and its tail typed into the composer -- so this is sized past any report a
/// terminal really sends and still finite, because a terminal that opens a
/// string and never closes it must not own the keyboard for the rest of the
/// session. Two things keep that bound from mattering in practice: a C0 byte
/// ends the string at once, so every binding a user could reach for -- Ctrl-C,
/// Return, Backspace -- is answered while one is open, and an `ESC` that is not
/// the first half of an `ST` ends it too, so an arrow key does the same.
const MOST_STRING_BYTES: usize = 4096;

/// The end of a bracketed paste, matched byte by byte.
const PASTE_END: &[u8] = b"\x1b[201~";

/// The start of one, matched byte by byte where the stage machine is not
/// running: inside a paste's quarantine ([`Decoder::PASTE_QUIET`]). The same
/// exact spelling [`csi`] admits.
const PASTE_START: &[u8] = b"\x1b[200~";

/// A multi-byte UTF-8 scalar, partly assembled.
#[derive(Debug, Clone, Copy)]
struct Partial {
    buf: [u8; 4],
    /// How many bytes are in hand.
    len: usize,
    /// How many *continuation* bytes the leading byte promised.
    need: usize,
}

/// Where in a sequence the machine is.
#[derive(Debug, Clone, Copy)]
enum Stage {
    /// Between sequences: the next byte is a character, a binding, or an ESC.
    Ground,
    /// An ESC with nothing after it yet, and when it arrived. `meta` when a
    /// second ESC came before the first had gone quiet: upstream's meta
    /// prefix, a bit of its stage (`escape_parser.zig:25`, `:552-555
    /// @481104fd`); with nothing behind it, the pair resolves one Escape after
    /// [`Decoder::PAIR_TIMEOUT`] and is a lone ESC from then on, `at` kept
    /// ([`Decoder::flush`]).
    Esc { at: Instant, meta: bool },
    /// `ESC [`, reading parameters into [`Decoder::params`]; `meta` behind a
    /// prefix, which the stage keeps (`setBaseEscapeStage`, `:291-293`).
    Csi { meta: bool },
    /// `ESC O`, waiting for the one byte that names the key; `meta` as
    /// [`Stage::Csi`]'s.
    Ss3 { meta: bool },
    /// `ESC ]`, inside a string sequence's body: `seen` bytes of it so far, and
    /// `esc` for an `ESC` that may be the first half of the `ST` that ends it.
    ///
    /// The same two states `super::probe` keeps for the one `OSC` a launch
    /// recognizes, and for the same reason: a string ends at a `BEL` or at
    /// `ESC \`, so an `ESC` inside one cannot be decided until the byte after
    /// it arrives.
    Osc { seen: usize, esc: bool },
    /// A sequence that outgrew [`MOST_BYTES`]: its bytes go nowhere until a
    /// final byte arrives or this counter reaches the same bound.
    Discard { seen: usize },
    /// A scalar the leading byte of which has arrived.
    Utf8(Partial),
}

/// What the end of a delivery made of a paste ([`Decoder::end_delivery`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// No paste ended in it: there was none, or the one that is open goes on
    /// into the next delivery.
    Quiet,
    /// A paste ended: it stands, and [`Action::PasteEnd`] is owed to whatever
    /// gathered it. `dropped` more bytes followed its end marker in the same
    /// delivery, and none of them was read as anything
    /// (`Settlement.finish{dropped_suffix_bytes}`, `paste_framing.zig:58-68,
    /// 159-165@481104fd`).
    Pasted { dropped: usize },
    /// No paste ended in it, but `dropped` bytes have arrived inside a settled
    /// paste's quarantine ([`Decoder::PASTE_QUIET`]) since it last said so,
    /// and none of them was read as anything.
    ///
    /// `again` is `None` the first time, which is the paste's own warning,
    /// owed once and only if [`Delivery::Pasted`] said nothing. It is the
    /// [`Hold`] when it is said again [`Decoder::PASTE_REPEAT`] or more after
    /// the last time, which xfx says in its own words, the hold's: because
    /// input kept arriving, or -- with `dropped` 0 -- because what holds the
    /// quarantine has changed since a repeat named it, by bytes held as a
    /// marker and not yet counted.
    Ignored { dropped: usize, again: Option<Hold> },
}

/// What is keeping a paste's quarantine on, when its warning is said again:
/// what it waits for. The sentence said for it names that, and only the
/// quiet's says what will end it -- the other two name what is still open and
/// no release point (`super::shell`'s `PASTE_UNTIL_END`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// The quiet: it ends once the input has stopped for
    /// [`Decoder::PASTE_QUIET`].
    Quiet,
    /// A paste begun behind the end marker is being dropped: a pause does
    /// nothing until that paste's own end marker arrives, and then the quiet
    /// holds the quarantine as before.
    Paste,
    /// A marker is read past its first byte: a pause does nothing until the
    /// sequence is finished or broken, by however many bytes that takes -- a
    /// byte that continues it (`2` after `ESC [`) keeps it held.
    Marker,
}

/// The input after a settled paste, until it has gone quiet
/// ([`Decoder::PASTE_QUIET`]).
#[derive(Debug, Clone, Copy)]
struct Quarantine {
    /// A timed-out continuation candidate remains a possible clipboard
    /// frame, including when the only byte seen so far is ESC. The first
    /// block is settled, so its continuation can only be discarded.
    discard_prefix: bool,
    /// Bytes counted since it last said so.
    unsaid: usize,
    /// When the paste's warning, or the last repeat of it, was owed.
    said_at: Option<Instant>,
    /// What the last repeat said holds the quarantine, if one has been said:
    /// a change in that, by held bytes alone, is owed too
    /// ([`Decoder::owed_warning`]). `None` after the first warning, which says
    /// what happened and promises nothing.
    said_hold: Option<Hold>,
    /// The readiness check that found nothing with no byte read since it, if
    /// there has been one: where the quiet began.
    quiet_since: Option<Instant>,
}

/// The byte-at-a-time terminal input decoder.
// Task 9's editor is the first caller.
#[allow(dead_code)]
pub(crate) struct Decoder {
    chord: Option<Chord>,
    stage: Stage,
    /// The parameter and intermediate bytes of the `CSI` being read, without
    /// its final byte.
    params: Vec<u8>,
    pasting: bool,
    last_paste_byte: Option<Instant>,
    stall_expiry_enabled: bool,
    /// How many bytes of [`PASTE_END`] have matched so far. The bytes
    /// themselves are known, so the count is the whole of the held prefix.
    matched: usize,
    /// How many bytes have arrived behind a paste's end marker in the delivery
    /// that carried it: `Some(0)` the moment the marker completes, and `None`
    /// again once that delivery is over ([`Self::end_delivery`]). While it is
    /// `Some`, an adjacent start marker can reopen the same frame. Other
    /// bytes count as unsafe suffix and are never decoded as keys.
    behind: Option<usize>,
    /// What follows a paste once it is settled, until the input has been quiet
    /// for [`Self::PASTE_QUIET`]: a byte is counted here and nothing else is
    /// done with it, as behind the marker.
    quarantine: Option<Quarantine>,
    /// Bytes a quarantine dropped and had not said yet when it ended -- a
    /// paste's start marker ended it, or the quiet did with a lone Escape held
    /// -- said at the next check ([`Self::end_delivery`], [`Self::still`]), so
    /// the end of a quarantine does not take its first warning with it.
    owed: usize,
    /// Behind an end marker and in the quarantine after it, where every byte
    /// is dropped, the paste markers are still followed ([`Self::follow`]):
    /// whether a paste's start marker has been seen there and its own end
    /// marker not yet -- a paste being dropped, which no quiet can end --
    /// and how many bytes of the marker looked for have matched. Inside such a
    /// paste only its end marker is looked for, as [`Self::pasted`] looks.
    dropping_paste: bool,
    following: usize,
    /// How many times the terminal was asked where its cursor is and has not
    /// said ([`Self::expect_cursor`]).
    cursor_asked: usize,
    /// The rows and columns it says its screen has, which it says first.
    screen: Option<(u16, u16)>,
}

/// `<row> ; <column>`, both from one, and nothing else.
fn cursor_report(params: &[u8]) -> Option<(u16, u16)> {
    pair(std::str::from_utf8(params).ok()?)
}

/// `8 ; <rows> ; <columns>`, what `CSI 18 t` is answered with.
fn screen_report(params: &[u8]) -> Option<(u16, u16)> {
    pair(std::str::from_utf8(params).ok()?.strip_prefix("8;")?)
}

fn pair(params: &str) -> Option<(u16, u16)> {
    let (row, column) = params.split_once(';')?;
    let place = |digits: &str| {
        let plain = digits.bytes().all(|byte| byte.is_ascii_digit());
        digits.parse().ok().filter(|at: &u16| plain && *at > 0)
    };
    Some((place(row)?, place(column)?))
}

// Task 9's editor is the first caller of these.
#[allow(dead_code)]
impl Decoder {
    /// How long a bare ESC waits for the sequence it might have started.
    ///
    /// Long enough for the rest of an arrow key to arrive through a
    /// multiplexer, short enough that pressing Escape feels like pressing a key
    /// rather than waiting for one.
    pub(crate) const ESC_TIMEOUT: Duration = Duration::from_millis(50);

    /// How long a pair of ESCs -- the meta prefix with nothing behind it yet
    /// -- waits before its stage resolves: fx's decoder's timeout
    /// (`input_escape_timeout_ms`, `main.zig:187@481104fd`). fx's monitor
    /// holds the first ESC of a pair and hands the second to its decoder at
    /// once (`theme_monitor.zig:85-88`), whose stage resolves this long after
    /// it (`terminal_action_decoder.zig:135-139`, `:174-183`); so here the
    /// pair resolves one Escape after this and keeps one lone ESC pending
    /// ([`Self::flush`]).
    pub(crate) const PAIR_TIMEOUT: Duration = Duration::from_millis(30);

    /// How long the input must have been quiet after a paste before a byte is
    /// a key again: a divergence from fx, for security (the module's
    /// "quarantined" section).
    ///
    /// [`Self::ESC_TIMEOUT`]'s bound: long enough for the rest of what a
    /// terminal is writing to arrive through a multiplexer -- the longest
    /// refill gap of a pty's queue PASTE-GAP measured was 3.7 ms, up to a load
    /// average of 20 on 18 cores (its `gap-probe.txt`), and this is more than
    /// four times that -- and short enough that the test harnesses' paced
    /// input (250 ms after a paste) clears it four times over. Both bounds are
    /// pinned (`paste_quiet_stays_within_what_was_measured`). Input a person
    /// types inside it is dropped and said; that is the trade, not a claim
    /// that nobody types that fast.
    pub(crate) const PASTE_QUIET: Duration = Duration::from_millis(50);

    /// How long input that keeps arriving inside a quarantine goes unsaid
    /// before it is said again: once a second, so a stream the user cannot see
    /// the end of is on the screen while it lasts, and a megabyte of it is a
    /// row or two rather than a row a turn.
    pub(crate) const PASTE_REPEAT: Duration = Duration::from_secs(1);
    const PASTE_STALL: Duration = Duration::from_millis(1000);

    pub(crate) fn new() -> Self {
        Self {
            chord: None,
            stage: Stage::Ground,
            params: Vec::new(),
            pasting: false,
            last_paste_byte: None,
            stall_expiry_enabled: true,
            matched: 0,
            behind: None,
            quarantine: None,
            owed: 0,
            dropping_paste: false,
            following: 0,
            cursor_asked: 0,
            screen: None,
        }
    }

    /// The terminal has been asked where its cursor is, and will say it in an
    /// [`Input::Cursor`]. Whether one is still to come is
    /// [`Self::expects_cursor`].
    pub(crate) fn expect_cursor(&mut self) {
        self.cursor_asked += 1;
    }

    pub(crate) fn expects_cursor(&self) -> bool {
        self.cursor_asked > 0
    }

    /// The question did not reach the terminal.
    pub(crate) fn unexpect_cursor(&mut self) {
        self.cursor_asked = self.cursor_asked.saturating_sub(1);
    }

    /// Whether a paste owns the input: between its markers, and behind its
    /// end marker until the delivery that carried the marker is over.
    pub(crate) fn pasting(&self) -> bool {
        self.pasting || self.behind.is_some()
    }

    /// Whether a settled paste's quarantine still owns the input
    /// ([`Self::PASTE_QUIET`]).
    pub(crate) fn quarantined(&self) -> bool {
        self.quarantine.is_some()
    }

    // Large pastes can take longer to decode than the quiet period. Bytes
    // being consumed by the UI are not a stall at the terminal.
    pub(crate) fn read_finished(&mut self, now: Instant) {
        if self.pasting() {
            self.last_paste_byte = Some(now);
        }
    }

    pub(crate) fn set_stall_expiry(&mut self, enabled: bool) {
        self.stall_expiry_enabled = enabled;
    }

    /// What holds the quarantine on now ([`Hold`]). A lone ESC held as a
    /// marker's first byte is not a hold of its own: the quiet drops it
    /// ([`Self::end_delivery`]).
    fn hold(&self) -> Hold {
        if self.dropping_paste {
            Hold::Paste
        } else if self.following > 1 || self.quarantine.is_some_and(|q| q.discard_prefix) {
            Hold::Marker
        } else {
            Hold::Quiet
        }
    }

    /// What the last repeat in this quarantine said holds it, while that is
    /// still what holds it: the one sentence about the quarantine that is true
    /// now (`super::shell::Shell::settle_input`). `None` with no quarantine,
    /// before a repeat has been said in this one -- a new quarantine starts
    /// with nothing said, whatever was said in the one before it -- and once
    /// what holds it has changed since.
    pub(crate) fn named_hold(&self) -> Option<Hold> {
        let said = self.quarantine.as_ref()?.said_hold?;
        (said == self.hold()).then_some(said)
    }

    /// What the quarantine owes the user at `now`, without settling, ending or
    /// starting anything: for a turn that stops at its read cap with input
    /// still waiting (`super::event_loop`'s `burst`), which makes no check that
    /// finds nothing -- so a stream that never pauses is still said. The
    /// quiet is not touched: input is arriving.
    pub(crate) fn still(&mut self, now: Instant) -> Delivery {
        let owed = std::mem::take(&mut self.owed);
        if owed > 0 {
            return Delivery::Ignored {
                dropped: owed,
                again: None,
            };
        }
        self.owed_warning(now)
    }

    /// The warning the quarantine owes at `now`, if any: the first, or a
    /// repeat [`Self::PASTE_REPEAT`] after the last, in the words of what
    /// holds it then. A repeat is owed for dropped input, and also when what
    /// holds the quarantine has changed since the last repeat said otherwise
    /// -- bytes held as a marker are not counted until it breaks, so `ESC [`
    /// alone after the quiet's sentence ("until input stops") changes the hold
    /// with nothing dropped, and the sentence on the screen would be false.
    fn owed_warning(&mut self, now: Instant) -> Delivery {
        let hold = self.hold();
        let Some(quarantine) = self.quarantine.as_mut() else {
            return Delivery::Quiet;
        };
        let changed = quarantine.said_hold.is_some_and(|said| said != hold);
        if quarantine.unsaid == 0 && !changed {
            return Delivery::Quiet;
        }
        let again = match quarantine.said_at {
            None => None,
            Some(at) if now.saturating_duration_since(at) >= Self::PASTE_REPEAT => Some(hold),
            Some(_) => return Delivery::Quiet,
        };
        quarantine.said_at = Some(now);
        quarantine.said_hold = again;
        Delivery::Ignored {
            dropped: std::mem::take(&mut quarantine.unsaid),
            again,
        }
    }

    /// The delivery the bytes fed so far arrived in is over: a readiness
    /// check, at `now`, found nothing more to read. Settles a paste whose end
    /// marker arrived in it (`settleDeliveryEpoch`,
    /// `paste_framing.zig:159-165@481104fd`), and starts its quarantine.
    ///
    /// Only the caller knows when that is -- the loop's readiness check
    /// (`super::event_loop`'s `burst`) -- and it is said once per drained
    /// burst, not once per read: a paste larger than one read is one delivery,
    /// and so is its end marker and an Enter one read behind it. It is said on
    /// every turn that finds nothing, an idle one too, and that is what ends a
    /// quarantine: two such checks [`Self::PASTE_QUIET`] apart with no byte
    /// fed between them mean the queue was empty all that while, however long
    /// the loop took between them -- and nothing half read: no paste being
    /// dropped to its end marker, no marker read past its first byte
    /// ([`Self::follow`]). A lone ESC held as a marker's first byte is dropped
    /// by the quiet, as the Escape key it was.
    pub(crate) fn end_delivery(&mut self, now: Instant) -> Delivery {
        // A partial adjacent start marker may straddle reads and empty checks.
        // If it stalls, keep the complete text and count its prefix as dropped.
        let discard_prefix =
            self.following > 0 && self.behind == Some(self.following) && !self.dropping_paste;
        if discard_prefix && (!self.stall_expiry_enabled || !self.stalled(now)) {
            return Delivery::Quiet;
        }
        // What a quarantine dropped before a paste's start marker ended it,
        // said here with the paste that followed or on its own.
        let owed = std::mem::take(&mut self.owed);
        if let Some(behind) = self.behind.take() {
            self.last_paste_byte = None;
            let dropped = behind.saturating_add(owed);
            self.quarantine = Some(Quarantine {
                discard_prefix,
                unsaid: 0,
                said_at: (dropped > 0).then_some(now),
                said_hold: None,
                quiet_since: Some(now),
            });
            return Delivery::Pasted { dropped };
        }
        if owed > 0 {
            return Delivery::Ignored {
                dropped: owed,
                again: None,
            };
        }
        // Nothing half read: no paste being dropped, and no marker read past
        // its first byte. A lone ESC held as one is the Escape key once the
        // input has been quiet, as the stage machine resolves a lone ESC after
        // `ESC_TIMEOUT`: dropped, so the quiet can end the quarantine.
        // The lone-ESC exception is only for a new key after settlement.
        let whole = self.hold() == Hold::Quiet;
        let Some(quarantine) = self.quarantine.as_mut() else {
            return Delivery::Quiet;
        };
        match quarantine.quiet_since {
            Some(since) if whole && now.saturating_duration_since(since) >= Self::PASTE_QUIET => {
                if self.following == 1 {
                    self.following = 0;
                    // The Escape is dropped input. If nothing has been said
                    // in this quarantine, it is owed at the next check, as the
                    // first warning is: the quarantine it was in is over.
                    if quarantine.said_at.is_none() {
                        self.owed = quarantine.unsaid.saturating_add(1);
                    }
                }
                self.quarantine = None;
                return Delivery::Quiet;
            }
            Some(_) => {}
            // Something was read since the last check that found nothing:
            // this one is where the quiet begins.
            None => quarantine.quiet_since = Some(now),
        }
        self.owed_warning(now)
    }

    fn stalled(&self, now: Instant) -> bool {
        self.last_paste_byte
            .is_some_and(|last| now.saturating_duration_since(last) >= Self::PASTE_STALL)
    }

    /// At a drained input check only, discard a stalled composer or sign-in
    /// frame together with its bytes. Decision prompts retain the frame until
    /// an end marker, so a delayed clipboard newline cannot approve anything.
    pub(crate) fn expire_paste(
        &mut self,
        now: Instant,
        capture: &mut super::paste::Capture,
    ) -> bool {
        if !self.pasting || !capture.expires() || !self.stalled(now) {
            return false;
        }
        capture.reset();
        self.pasting = false;
        self.last_paste_byte = None;
        self.matched = 0;
        true
    }

    /// Feeds one byte, in arrival order, appending whatever it completed.
    /// The key report accompanies only the last event produced by this call.
    pub(crate) fn feed(&mut self, byte: u8, now: Instant, out: &mut Vec<Input>) -> KeyReport {
        self.chord = None;
        self.feed_byte(byte, now, out);
        if self.pasting() {
            self.last_paste_byte = Some(now);
        }
        KeyReport::from_chord(self.chord.take())
    }

    fn feed_byte(&mut self, byte: u8, now: Instant, out: &mut Vec<Input>) {
        // Only an exact start marker immediately after the end marker is
        // a continuation. A mismatching suffix is still followed through
        // quarantine, but none of its bytes can become keys.
        if let Some(behind) = self.behind.as_mut() {
            *behind = behind.saturating_add(1);
            let adjacent = *behind == PASTE_START.len();
            if self.follow(byte) && adjacent {
                self.behind = None;
                self.dropping_paste = false;
                self.pasting = true;
            }
            return;
        }
        // And after the paste is settled, until the input has gone quiet: the
        // same, and the byte means the quiet has not begun -- except a paste's
        // start marker, which begins a paste.
        if self.quarantine.is_some() {
            let held = self.following;
            let dropping = self.dropping_paste;
            let began = self.follow(byte);
            let Some(quarantine) = self.quarantine.as_mut() else {
                return;
            };
            quarantine.quiet_since = None;
            if quarantine.discard_prefix {
                // follow() starts dropping the whole frame on a complete
                // marker. A mismatch ends this hold, and its breaking byte
                // is dropped too. A new ESC is the next possible marker.
                quarantine.discard_prefix = self.following == held + 1;
                if self.following != 1 {
                    quarantine.unsaid = quarantine.unsaid.saturating_add(1);
                }
                return;
            }
            if dropping {
                // A paste being dropped: all of it is dropped input.
                quarantine.unsaid = quarantine.unsaid.saturating_add(1);
                return;
            }
            if began {
                // A paste's start marker: a paste begins, as the stage
                // machine begins one ([`Self::in_csi`]). What the quarantine
                // dropped and has not said yet is owed. The stage is `Ground`
                // here, as it is wherever a paste is settled.
                if quarantine.said_at.is_none() {
                    self.owed = quarantine.unsaid;
                }
                self.quarantine = None;
                self.dropping_paste = false;
                self.pasting = true;
                self.matched = 0;
                out.push(Input::Action(Action::PasteStart));
                return;
            }
            // Bytes that may be a start marker are held, as `pasted` holds an
            // end marker's; once it breaks they were input, and are dropped
            // with this byte -- unless this byte begins a marker of its own.
            if self.following != held + 1 {
                let dropped = held + 1 - self.following;
                quarantine.unsaid = quarantine.unsaid.saturating_add(dropped);
            }
            return;
        }
        // First, and before any stage is consulted: inside a paste there is
        // nothing to decode but the end marker.
        if self.pasting {
            self.pasted(byte, |content| out.push(Input::PasteByte(content)));
            return;
        }
        // A bare ESC that has gone quiet is the Escape key, whatever arrives
        // next. The loop flushes every tick so this is normally settled
        // already; it is here so that a caller which feeds a burst without
        // flushing still cannot read one keystroke as part of another.
        self.flush(now, out);
        match self.stage {
            Stage::Ground => self.ground(byte, now, out),
            Stage::Esc { meta, .. } => self.after_escape(byte, now, meta, out),
            Stage::Csi { meta } => self.in_csi(byte, now, meta, out),
            Stage::Ss3 { meta } if carriable(byte) => {
                self.stage = Stage::Ground;
                self.chord = match byte {
                    b'P'..=b'S' => Chord::new(Key::Function(1 + byte - b'P'), 0, meta),
                    _ => Chord::navigation(byte, 0, meta),
                };
                out.push(Input::Action(ss3(byte, meta)));
            }
            // A byte no sequence can carry: the sequence is abandoned and the
            // byte is decoded on its own. `in_csi` and `discarding` make the
            // same check for themselves.
            Stage::Ss3 { .. } => self.intruded(byte, now, out),
            Stage::Osc { seen, esc } => self.in_osc(byte, now, seen, esc, out),
            Stage::Discard { seen } => self.discarding(byte, now, seen, out),
            Stage::Utf8(partial) => self.in_utf8(byte, now, partial, out),
        }
    }

    /// Resolves what only the passage of time can resolve.
    ///
    /// Two things, both about a pending ESC: a bare ESC older than
    /// [`ESC_TIMEOUT`](Self::ESC_TIMEOUT) is the Escape key, and a meta
    /// prefix with nothing behind it is two, as fx delivers the pair, in two
    /// steps. fx's theme monitor, started at every launch, holds the first
    /// ESC and hands the second to the key decoder at once
    /// (`theme_monitor.zig:82-93`, `app_bootstrap_runtime.zig:481-483
    /// @481104fd`), which resolves it (and any ESC after it) as one Escape
    /// [`PAIR_TIMEOUT`](Self::PAIR_TIMEOUT) later (`escape_parser.zig:327-329`,
    /// `terminal_action_decoder.zig:174-183`, `main.zig:187`) -- copied: one
    /// Escape then, and the pair becomes one lone ESC, so a key that comes
    /// after reads behind a bare ESC as fx's held one does (`[ A` is Up,
    /// Ctrl-C an Escape and a Cancel). The held one is the second Escape once
    /// its own hold runs out: fx's clock for it restarts at the second ESC
    /// (`theme_monitor.zig:85-88`), and so does this one's (`at`), but its
    /// length is xfx's one quiet, `ESC_TIMEOUT`, where fx holds it 75 ms
    /// (`:7`, `:150-164`) and its decoder 30 ms more -- ESC-MONITOR-TIMING's.
    /// An unfinished `CSI` is deliberately **not** resolved here -- it is a
    /// sequence still arriving, and a clock that cut it in half would turn an
    /// arrow key under load into two events the user never typed.
    pub(crate) fn flush(&mut self, now: Instant, out: &mut Vec<Input>) {
        let Stage::Esc { at, meta } = self.stage else {
            return;
        };
        let quiet = now.saturating_duration_since(at);
        if meta && quiet >= Self::PAIR_TIMEOUT {
            out.push(Input::Action(Action::Escape));
            self.stage = Stage::Esc { at, meta: false };
        }
        if quiet >= Self::ESC_TIMEOUT {
            self.stage = Stage::Ground;
            out.push(Input::Action(Action::Escape));
        }
    }

    /// Follows the paste markers through a byte that is dropped: behind an
    /// end marker, or in the quarantine after it. Outside a paste the marker
    /// looked for is a start marker, and inside one only its end marker, the
    /// grammar [`Self::pasted`] reads; so a start marker inside a paste is
    /// content rather than a frame within a frame, and the end marker a
    /// terminal writes after every paste closes whatever a clipboard opened.
    /// True when `byte` completed a start marker.
    fn follow(&mut self, byte: u8) -> bool {
        let marker = if self.dropping_paste {
            PASTE_END
        } else {
            PASTE_START
        };
        if byte != marker[self.following] {
            self.following = usize::from(byte == marker[0]);
            return false;
        }
        self.following += 1;
        if self.following < marker.len() {
            return false;
        }
        self.following = 0;
        self.dropping_paste = !self.dropping_paste;
        self.dropping_paste
    }

    /// Route a frame's payload straight to its owner. In particular, secret
    /// bytes never enter the ordinary event vector. A false result means the
    /// caller must pass this byte to feed for framing or key decoding.
    pub(crate) fn capture_byte(
        &mut self,
        byte: u8,
        now: Instant,
        capture: &mut super::paste::Capture,
    ) -> bool {
        if !self.pasting {
            return false;
        }
        self.pasted(byte, |content| capture.byte(content));
        self.last_paste_byte = Some(now);
        true
    }

    /// One byte between the paste markers.
    fn pasted(&mut self, byte: u8, mut put: impl FnMut(u8)) {
        if byte == PASTE_END[self.matched] {
            self.matched += 1;
            if self.matched == PASTE_END.len() {
                // The marker, but not yet the paste's end: that is the
                // delivery's to say ([`Self::end_delivery`]), once it is known
                // whether anything followed.
                self.matched = 0;
                self.pasting = false;
                self.behind = Some(0);
            }
            return;
        }
        // The prefix broke, so what was held back was content. It goes out
        // first, in order, and the byte that broke it may open a prefix of its
        // own -- pasted text carrying `ESC [ 2` immediately before the real end
        // marker is the case that needs this.
        for held in PASTE_END.iter().take(self.matched) {
            put(*held);
        }
        if byte == PASTE_END[0] {
            self.matched = 1;
        } else {
            self.matched = 0;
            put(byte);
        }
    }

    /// One byte with no sequence in progress.
    fn ground(&mut self, byte: u8, now: Instant, out: &mut Vec<Input>) {
        match byte {
            0x1b => {
                self.stage = Stage::Esc {
                    at: now,
                    meta: false,
                }
            }
            // The closed control table. Everything it does not name is
            // `Ignore`, which is what keeps a control out of the text.
            0x00..=0x1f | 0x7f => {
                self.chord = Chord::control(byte);
                out.push(Input::Action(control(byte)));
            }
            0x20..=0x7e => out.push(Input::Text(byte as char)),
            // A leading byte promises its continuations. Anything else up here
            // -- a stray continuation, an overlong lead, a byte no scalar
            // starts with -- is dropped rather than shown as a replacement
            // character the user did not type.
            0xc2..=0xf4 => {
                let need = match byte {
                    0xc2..=0xdf => 1,
                    0xe0..=0xef => 2,
                    _ => 3,
                };
                let mut buf = [0u8; 4];
                buf[0] = byte;
                self.stage = Stage::Utf8(Partial { buf, len: 1, need });
            }
            _ => {}
        }
    }

    /// The byte after a bare ESC, or after two (`meta`): upstream's bare
    /// stage (`escape_parser.zig:501-560@481104fd`), which reads every byte
    /// alike behind the prefix but the two that begin a sequence, which keep
    /// it (`:502-514`), and the ESC, which sets it (`:552-555`).
    fn after_escape(&mut self, byte: u8, now: Instant, meta: bool, out: &mut Vec<Input>) {
        if !matches!(byte, b'[' | b'O' | b']') && (b' '..=b'~').contains(&byte) {
            let mask = if byte.is_ascii_uppercase() {
                ALT | SHIFT
            } else {
                ALT
            };
            self.chord = Chord::kitty(u32::from(byte), mask, meta);
        }
        match byte {
            b'[' => {
                self.params.clear();
                self.stage = Stage::Csi { meta };
            }
            b'O' => self.stage = Stage::Ss3 { meta },
            // A second ESC before the first has gone quiet: the meta prefix,
            // and no event, the clock started again from this byte -- in fx
            // the second reaches the decoder first, at its ground stage, which
            // starts the clock (`beginEscape`, `terminal_action_decoder.zig:42-44`,
            // `:186-192`). A third keeps the prefix and starts the clock again
            // (`:84-88`, an ESC while a stage is pending). With nothing
            // behind it, the pair resolves one Escape after `PAIR_TIMEOUT` and
            // one after the quiet, two as fx delivers it ([`Self::flush`]),
            // and so are a person's two presses a quiet apart: the gesture's
            // two taps either way.
            0x1b => {
                self.stage = Stage::Esc {
                    at: now,
                    meta: true,
                }
            }
            // A string sequence -- `OSC` -- which is the terminal talking about
            // itself rather than a key: a background report it was asked for,
            // a foreground one, a clipboard. Its body is *text*, and a decoder
            // that stopped here would put `11;rgb:1e1e/1e1e/1e1e` in the
            // composer and the user's clipboard with it. It is consumed to its
            // terminator instead ([`Self::in_osc`]). Behind a second ESC the
            // first was the Escape key: a report is not a key a prefix can
            // belong to, and upstream's key decoder never sees one there
            // (its theme monitor reads every byte first and hands a lone ESC
            // on, `theme_monitor.zig:85-88`, `main.zig:3127-3134`).
            b']' => {
                if meta {
                    out.push(Input::Action(Action::Escape));
                }
                self.stage = Stage::Osc {
                    seen: 0,
                    esc: false,
                }
            }
            // Alt-Backspace, which every terminal in use spells this way, and
            // the one exception to the replay below. Replayed it would be
            // `Escape` + `Backspace`, so two Alt-Backspaces would be two
            // Escapes inside the double-Esc window and the gesture that throws
            // the whole draft away would fire on a keystroke that means delete
            // *one word* and keep the rest (`super::gesture`). One keystroke,
            // one action: upstream's `delete_word_left` (:547-552), which
            // is not Ctrl-W's whitespace kill.
            0x7f | 0x08 => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::DeleteWordBackward));
            }
            // Alt-Enter, in the spelling a terminal without a key protocol
            // uses (`escape_parser.zig` at `c1db919`, :515-519), and the second
            // exception for the same reason as the first: replayed it would be
            // `Escape` + `Submit`, a prompt sent on the key that means "a new
            // line, not yet" -- and two of them the double-Esc gesture as well.
            // One keystroke, the action its `CSI 13 ; 3 u` spelling has.
            b'\r' | b'\n' => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::InsertNewline));
            }
            // Behind the prefix, a C0 is upstream's `.ignore` and goes with
            // it: the replay below is for a bare ESC alone (`prior_stage ==
            // 1`, `terminal_action_decoder.zig:92-101`; the prefixed stage
            // is `0x81`).
            0x00..=0x1f if meta => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::Ignore));
            }
            // No sequence carries a C0 in this position, so the ESC was the
            // Escape key and this byte is its own keystroke. Both of them, in
            // that order.
            0x00..=0x1f => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::Escape));
                self.ground(byte, now, out);
            }
            // Alt-b, Alt-f and Alt-d in the spelling a terminal without a key
            // protocol uses (`escape_parser.zig` at `c1db919`, :529-546): the
            // word moves the modified arrows already make, and the forward
            // word delete. Lower case only, as upstream reads them. Alt-b and
            // Alt-f are their own actions, which a choice reads differently
            // from the arrows ([`Action::AltB`], [`Action::AltF`]).
            b'b' => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::AltB));
            }
            b'f' => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::AltF));
            }
            b'd' => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::DeleteWordRight));
            }
            // Any other `ESC` + a printable byte is an Alt key this session
            // binds nothing to. Ignored rather than replayed: replaying would
            // put the character in the composer *and* fire whatever `Escape`
            // fires, which is the one thing the user cannot have meant by a
            // single keystroke.
            _ => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::Ignore));
            }
        }
    }

    /// One byte inside `ESC [ ...`, behind the meta prefix or not (`meta`).
    fn in_csi(&mut self, byte: u8, now: Instant, meta: bool, out: &mut Vec<Input>) {
        if !carriable(byte) {
            self.intruded(byte, now, out);
            return;
        }
        if self.params.len() >= MOST_BYTES {
            self.discarding(byte, now, 0, out);
            return;
        }
        match byte {
            // Parameter and intermediate bytes.
            0x20..=0x3f => self.params.push(byte),
            // `carriable` has already bounded the byte to `0x20..=0x7e`, so
            // everything left is `0x40..=0x7e`: the final byte, which is what
            // the sequence means.
            _ => {
                self.stage = Stage::Ground;
                // Before the key table, because this is not a key. A terminal
                // that was asked to report background changes
                // ([`super::term::MODE_SET`]) sends `CSI ? 997 ; N n` on its
                // own, and the parameters are matched exactly
                // ([`super::theme::notification`]) -- anything else with this
                // final byte falls through and becomes the
                // [`Action::Ignore`] every unbound sequence becomes, which is
                // what keeps the keystroke behind it a keystroke.
                // Behind a second ESC the first was the Escape key, as before
                // an `OSC` ([`Self::after_escape`]).
                if byte == b'n' {
                    if let Some(mode) = super::theme::notification(&self.params) {
                        if meta {
                            out.push(Input::Action(Action::Escape));
                        }
                        out.push(Input::Report(mode));
                        return;
                    }
                }
                // Only once it was asked: the same bytes are F3 with a
                // modifier, on the first row.
                if byte == b'R' && self.cursor_asked > 0 {
                    if let Some(cursor) = cursor_report(&self.params) {
                        if meta {
                            out.push(Input::Action(Action::Escape));
                        }
                        self.cursor_asked -= 1;
                        let screen = self.screen.take();
                        out.push(Input::Cursor(Said {
                            cursor,
                            screen,
                            since: self.cursor_asked,
                        }));
                        return;
                    }
                }
                if byte == b't' && self.cursor_asked > 0 {
                    if let Some(screen) = screen_report(&self.params) {
                        self.screen = Some(screen);
                    }
                }
                let input = csi(&self.params, byte, meta, &mut self.chord);
                if input == Input::Action(Action::PasteStart) {
                    self.pasting = true;
                    self.matched = 0;
                }
                out.push(input);
            }
        }
    }

    /// One byte inside `ESC ] ...`.
    ///
    /// The string is consumed whole and reported as one [`Action::Ignore`] --
    /// the same answer a well-formed sequence with no binding gets, for the
    /// same reason: "the terminal sent a report" and "the terminal sent
    /// nothing" are different facts, and only the first accounts for the bytes
    /// that were read. **Nothing of the body is ever emitted**, which is the
    /// whole point: an `OSC 52` reply carries a clipboard and an `OSC 11` reply
    /// carries a colour, and neither is something the user typed.
    ///
    /// Three things end one, and the last two are why a report cannot cost a
    /// keystroke:
    ///
    /// * a `BEL`, or the `ESC \` of an `ST` -- the two terminators a terminal
    ///   really writes;
    /// * an `ESC` that turns out **not** to be an `ST`, which ends the string;
    ///   what that `ESC` then is depends on the byte behind it -- an introducer
    ///   when a sequence can begin with that byte, so the arrow key behind a
    ///   truncated report is still an arrow key, and **nothing at all** when it
    ///   is a C0 or `DEL`, because an Escape synthesized there is a keystroke
    ///   nobody made and two of them empty the composer;
    /// * any other C0 byte or `DEL`, which no string carries -- so a Ctrl-C
    ///   pressed while a report is open cancels the turn instead of being eaten
    ///   by it ([`Self::intruded`], which is the same rule a `CSI` has).
    ///
    /// And [`MOST_STRING_BYTES`] bounds the rest, so a terminal that never
    /// closes one gives the keyboard back.
    fn in_osc(&mut self, byte: u8, now: Instant, seen: usize, esc: bool, out: &mut Vec<Input>) {
        if esc {
            if byte == b'\\' {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::Ignore));
                return;
            }
            // The `ESC` was not the first half of an `ST`. The string is over,
            // and what that `ESC` is depends entirely on the byte behind it.
            out.push(Input::Action(Action::Ignore));
            // Anything a real escape sequence can carry in this position -- a
            // `[`, an `O`, another `]`, or the printable byte of an Alt-key:
            // the `ESC` is that sequence's introducer and the two are decoded
            // together, because handing back only the byte would put a bare `[`
            // in the composer where a cursor key was. A byte above `DEL` goes
            // here too, and deliberately: `ESC` + a scalar's lead byte is
            // Alt-something, which this phase ignores rather than typing, and
            // the tail of a report the terminal truncated is not text the user
            // asked for.
            if !matches!(byte, 0x00..=0x1f | 0x7f) {
                self.stage = Stage::Esc {
                    at: now,
                    meta: false,
                };
                self.after_escape(byte, now, false, out);
                return;
            }
            // A C0 or `DEL`. **No `ESC` is handed back here**, and that is the
            // whole of the difference: [`Self::after_escape`] answers "an `ESC`
            // with a control behind it" with *the Escape key and then that
            // control*, which is right for a key the user pressed and wrong for
            // this one -- the `ESC` came out of a report xfx asked for, and
            // nothing in the stream is evidence anybody pressed Escape.
            //
            // The synthesized press is not cosmetic. Two Escapes inside
            // `super::gesture::CLEAR_WINDOW` are the gesture that empties the
            // composer, so `OSC ... ESC ESC` -- a report truncated by a real
            // Escape key -- would count as both presses and throw the draft
            // away; and `OSC ... ESC` + Ctrl-C would arm that gesture on the
            // way to cancelling the turn. So the string ends and the byte is
            // decoded as the keystroke it is, on its own.
            self.stage = Stage::Ground;
            self.ground(byte, now, out);
            return;
        }
        match byte {
            0x07 => {
                self.stage = Stage::Ground;
                out.push(Input::Action(Action::Ignore));
            }
            0x1b => {
                self.stage = Stage::Osc {
                    seen: seen.saturating_add(1),
                    esc: true,
                };
            }
            0x00..=0x1f | 0x7f => self.intruded(byte, now, out),
            _ if seen >= MOST_STRING_BYTES => self.intruded(byte, now, out),
            _ => {
                self.stage = Stage::Osc {
                    seen: seen.saturating_add(1),
                    esc: false,
                };
            }
        }
    }

    /// One byte of a sequence that outgrew its bound.
    fn discarding(&mut self, byte: u8, now: Instant, seen: usize, out: &mut Vec<Input>) {
        if !carriable(byte) {
            self.intruded(byte, now, out);
            return;
        }
        let seen = seen + 1;
        if (0x40..=0x7e).contains(&byte) || seen >= MOST_BYTES {
            self.stage = Stage::Ground;
            out.push(Input::Action(Action::Ignore));
        } else {
            self.stage = Stage::Discard { seen };
        }
    }

    /// Abandons the sequence in progress, because `byte` cannot be part of one,
    /// and decodes that byte on its own.
    ///
    /// The sequence is [`Action::Ignore`] -- it is unknown, and emitting the
    /// `ESC` it swallowed would be the phantom escape again -- and the byte is
    /// whatever it means in [`Stage::Ground`]. Eating it with the sequence
    /// would lose a keystroke the user really typed, which is the same defect
    /// the escape replay exists to prevent.
    fn intruded(&mut self, byte: u8, now: Instant, out: &mut Vec<Input>) {
        self.stage = Stage::Ground;
        out.push(Input::Action(Action::Ignore));
        self.ground(byte, now, out);
    }

    /// One byte of a multi-byte scalar.
    fn in_utf8(&mut self, byte: u8, now: Instant, partial: Partial, out: &mut Vec<Input>) {
        let Partial { mut buf, len, need } = partial;
        if !(0x80..=0xbf).contains(&byte) {
            // The scalar was truncated. Its bytes are dropped -- there is no
            // character in them to show -- but this byte is a fresh keystroke
            // and is decoded as one rather than eaten with them.
            self.stage = Stage::Ground;
            self.ground(byte, now, out);
            return;
        }
        buf[len] = byte;
        let len = len + 1;
        if len <= need {
            self.stage = Stage::Utf8(Partial { buf, len, need });
            return;
        }
        self.stage = Stage::Ground;
        // `from_utf8` rather than assembling the scalar by hand: it is what
        // rejects an overlong encoding and a surrogate half, both of which are
        // byte sequences a terminal can send and neither of which is a
        // character.
        let Ok(text) = std::str::from_utf8(&buf[..len]) else {
            return;
        };
        let Some(scalar) = text.chars().next() else {
            return;
        };
        out.push(if scalar.is_control() {
            // The C1 controls are spelled in valid UTF-8 and a terminal obeys
            // some of them. They are keystrokes with no binding, not text.
            Input::Action(Action::Ignore)
        } else {
            Input::Text(scalar)
        });
    }
}

/// Whether an escape sequence can carry this byte at all.
///
/// Everything between a `CSI` and its final byte is printable ASCII: the
/// parameter, intermediate and final ranges tile `0x20..=0x7e` and nothing
/// else. A C0, a DEL or a high byte in the middle of a sequence is therefore
/// not part of it -- it is a keystroke that arrived while a malformed sequence
/// was still open, and it is decoded rather than eaten (see
/// [`Decoder::intruded`]).
fn carriable(byte: u8) -> bool {
    (0x20..=0x7e).contains(&byte)
}

/// What one C0 byte or DEL means (`shortcuts.zig:11-30`).
///
/// Closed on purpose: a byte with no row here is [`Action::Ignore`] and never a
/// character. `0x09` is the one worth naming -- a tab that became *text* would
/// be a control in the composer, then in the transcript, and finally on the
/// wire back to the terminal, so it is a named action instead
/// ([`Action::Tab`]).
fn control(byte: u8) -> Action {
    match byte {
        0x01 => Action::Home,
        // A raw byte to upstream rather than its cursor key: an approval's
        // choice and a question's leave it alone, and the full transcript
        // leaves it to the composer ([`Action::ComposerLeft`]).
        0x02 => Action::ComposerLeft,
        0x03 => Action::Cancel,
        0x04 => Action::Eof,
        0x05 => Action::End,
        0x06 => Action::ComposerRight,
        0x08 | 0x7f => Action::Backspace,
        0x09 => Action::Tab,
        0x0a => Action::ControlJ,
        0x0b => Action::ControlK,
        0x0c => Action::Redraw,
        0x0d => Action::Submit,
        0x0e => Action::HistoryNext,
        // `controlByteFeatureAction` (`escape_parser.zig` at `c1db919`, :270).
        0x0f => Action::ToggleTranscript,
        0x10 => Action::ControlP,
        0x15 => Action::KillToStart,
        0x16 => Action::PasteImage,
        0x17 => Action::DeleteWordLeft,
        0x19 => Action::Yank,
        0x1f => Action::Undo,
        _ => Action::Ignore,
    }
}

/// What a completed `ESC [ <params> <final>` means.
///
/// The paste markers are matched **as bytes**, before any number is read. A
/// numeric comparison accepts spellings no terminal emits -- `CSI 0200 ~` and
/// `CSI 200 ; 1 ~` both *parse* as 200 -- and the paste markers are where that
/// stops being cosmetic: [`Decoder::pasted`] matches the end marker byte for
/// byte, so a decoder that opened a paste on `CSI 0200 ~` could never be closed
/// by the same spelling. A stream that opens one is latched into paste mode,
/// and every keystroke after it is content. Exact both ways, or the two halves
/// disagree; upstream's markers are exact too (`digit_count == 3`,
/// `escape_parser.zig:625-626@481104fd`).
///
/// Every other tilde sequence is read as upstream reads it, each field a number
/// ([`tilde_report`]). The rest are matched **in the exact shapes a terminal
/// sends a key in**: a cursor key's modifier ([`modifier`]), and a kitty key
/// report's fields, each accepted only in its canonical spelling ([`decimal`]),
/// which makes that reading one-to-one -- stricter than upstream's numbers,
/// recorded in `docs/parity.md`.
///
/// Everything that is not one of these shapes is [`Action::Ignore`], which is
/// the same answer the bounded discard gives and for the same reason: an input
/// this session cannot name is not one it should guess at. `CSI 999 C` is not
/// an arrow key, and a private-parameter sequence (`?`, `>`, `<`, `=`) is a
/// terminal talking about itself rather than a key at all -- both fail the
/// shape check without needing a case of their own.
///
/// An [`Input`] rather than an [`Action`] because a key report can be a
/// character: a keypad digit, or Shift+Space ([`replayed`]).
///
/// `meta` is upstream's meta prefix, a second `ESC` in front
/// (`escape_parser.zig:552-555@481104fd`). The cursor keys read it as Alt's
/// bit, which is where `modifiedArrowAction` reads it (`:83`), and a key
/// report where `kittyUnicodeKeyAction` does ([`kitty_key`]); the tilde keys,
/// the paste markers and Shift-Tab read none (`:569`, `:620-636`, `:694-719`,
/// `:723-725`).
fn csi(params: &[u8], final_byte: u8, meta: bool, chord: &mut Option<Chord>) -> Input {
    match final_byte {
        // The paste markers in their one spelling, then every tilde key --
        // Home `1` and rxvt's `7`, Delete `3`, End `4` and rxvt's `8`, the
        // page keys `5` and `6` (`escape_parser.zig:628-635@481104fd`), bare
        // or with a modifier -- and xterm's `modifyOtherKeys` key report, as
        // upstream reads them.
        b'~' => match params {
            b"200" => Input::Action(Action::PasteStart),
            b"201" => Input::Action(Action::PasteEnd),
            _ => tilde_report(params, meta, chord),
        },
        // The cursor keys, bare or with one modifier.
        b'A' | b'B' | b'C' | b'D' | b'H' | b'F' => {
            let Some(mask) = modifier(params) else {
                return Input::Action(Action::Ignore);
            };
            *chord = Chord::navigation(final_byte, mask, meta);
            Input::Action(cursor(final_byte, prefixed(mask, meta)))
        }
        // Kitty's spelling of a key report.
        b'u' => report(params, meta, chord),
        // Shift-Tab, bare or with a modifier (`escape_parser.zig:569`,
        // `:723-725`): upstream reads any modifier as the same key, and a
        // modifier field of `1` -- none at all -- is not a spelling it has.
        b'Z' => match modifier(params) {
            Some(0) if params.is_empty() => Input::Action(Action::BackTab),
            Some(mask) if mask > 0 => Input::Action(Action::BackTab),
            _ => Input::Action(Action::Ignore),
        },
        _ => Input::Action(Action::Ignore),
    }
}

/// What a cursor key means under a modifier mask: this decoder's main-row
/// table for the arrows, Home and End, and the one the keypad's are resolved
/// through as well ([`kitty_key`]).
///
/// Every modifier is read in upstream's order (`modifiedArrowAction`,
/// `escape_parser.zig:73-108@481104fd`), but for Shift beside Ctrl on Up and
/// Down. Super first, whatever else is held: Up and Home the draft's start
/// ([`Action::DraftStart`]), Down and End its end, Left and Right the line's
/// edges ([`Action::LineStart`], `line_start`/`line_end`). Then Alt: Up and
/// Down by paragraph ([`Action::ParagraphUp`]), Left and Right by word, and
/// Home and End the plain keys -- the arm has no row for them, so the plain
/// key follows (`:83-89`, `:166`, `:727-733`), Ctrl or Shift held too. Then
/// Ctrl: Left and Right by word, Up and Down `visual_up`
/// ([`Action::ComposerUp`]), Home and End the draft's edges (`:95-96`). Then
/// Shift: Up and Down `visual_up` extending a selection ([`Action::SelectUp`],
/// with Ctrl or without), Left and Right the step ([`Action::ComposerLeft`]),
/// Home and End the line's edges (`:104-105`). Upstream reads Ctrl before
/// Shift on Up and Down and gives both the one move, Shift's selection apart;
/// the surface that tells the selection apart is a question's choice, which
/// moves on it alone (`src/ui/input/runtime.zig:184-189`), and Shift-Alt-Up is
/// `paragraph_up` to it, which it does not. The selection Shift would extend
/// is dropped (COMPOSER-SELECTION-EXTEND), `shifted` remembering it. A mask
/// with none of the four is the key, as upstream's table answers `null` and
/// the plain key follows (`escape_parser.zig:727-733`); the other four bits --
/// Hyper, Meta's, Caps Lock and Num Lock -- are not read, as upstream reads
/// none of them. The meta prefix comes here as Alt's bit ([`prefixed`]).
fn cursor(letter: u8, mask: u8) -> Action {
    let word = mask & (ALT | CTRL) != 0;
    let alt = mask & ALT != 0;
    let ctrl = mask & CTRL != 0;
    let shifted = mask & SHIFT != 0;
    let held_super = mask & SUPER != 0;
    match letter {
        b'A' | b'H' if held_super => Action::DraftStart { shifted },
        b'B' | b'F' if held_super => Action::DraftEnd { shifted },
        b'D' if held_super => Action::LineStart { shifted },
        b'C' if held_super => Action::LineEnd { shifted },
        b'A' if alt => Action::ParagraphUp,
        b'B' if alt => Action::ParagraphDown,
        b'A' if shifted => Action::SelectUp,
        b'B' if shifted => Action::SelectDown,
        b'A' if word => Action::ComposerUp,
        b'B' if word => Action::ComposerDown,
        b'A' => Action::Up,
        b'B' => Action::Down,
        b'C' if word => Action::WordRight,
        b'C' if shifted => Action::ComposerRight,
        b'C' => Action::Right,
        b'D' if word => Action::WordLeft,
        b'D' if shifted => Action::ComposerLeft,
        b'D' => Action::Left,
        b'H' if alt => Action::Home,
        b'H' if ctrl => Action::DraftStart { shifted },
        b'H' if shifted => Action::LineStart { shifted },
        b'H' => Action::Home,
        _ if alt => Action::End,
        _ if ctrl => Action::DraftEnd { shifted },
        _ if shifted => Action::LineEnd { shifted },
        _ => Action::End,
    }
}

/// `CSI <code> u`, `CSI <code> ; <modifier> u` or
/// `CSI <code> ; <modifier> : <event> u` -- kitty's key report
/// (`escape_parser.zig` at `c1db919`, :613-619, :686-692 and :756-780).
///
/// The event type is the one rule here that is not [`kitty_key`]'s: a press
/// (`1`) or a repeat (`2`) is the key, and a release (`3`) -- or anything else
/// -- is not a keystroke at all, because a release that acted would close a
/// panel or move the caret a second time for one key. Upstream reads it on
/// every report (`c1db919`; `ef1d0d0` read it on keycode 27 alone, :570).
///
/// Stricter than upstream in the grammar only, never in what a well-formed
/// report means: a field upstream would fold into a number from a spelling no
/// terminal emits -- a leading zero, a modifier of `0`, a third `;` field --
/// is [`Action::Ignore`] here, for the reason [`csi`] gives.
fn report(params: &[u8], meta: bool, chord: &mut Option<Chord>) -> Input {
    let ignore = Input::Action(Action::Ignore);
    let mut fields = params.split(|byte| *byte == b';');
    let (Some(code), modifier, None) = (fields.next(), fields.next(), fields.next()) else {
        return ignore;
    };
    let Some(code) = decimal(code, KEYCODE_DIGITS) else {
        return ignore;
    };
    let Some(modifier) = modifier else {
        return kitty_key(code, 0, meta);
    };
    let mut parts = modifier.split(|byte| *byte == b':');
    let (Some(mask), event, None) = (parts.next(), parts.next(), parts.next()) else {
        return ignore;
    };
    let Some(mask) = key_modifiers(mask) else {
        return ignore;
    };
    match event {
        None | Some(b"1" | b"2") => {
            *chord = Chord::kitty(code, mask, meta);
            kitty_key(code, mask, meta)
        }
        Some(_) => ignore,
    }
}

/// `CSI <key> ~`, `CSI <key> ; <modifier> ~` or `CSI <a> ; <modifier> ;
/// <code> ~`: a tilde key, bare or held with a modifier, or xterm's
/// `modifyOtherKeys` spelling of a key report, read as upstream's tilde
/// stages read it (`escape_parser.zig:583-636`, `:662-755@481104fd`).
///
/// Every field is a number ([`tilde_field`]): a leading zero is the number, an
/// empty second or third field is `0`, a field past 65535 is 65535. The first
/// needs a digit, which is what starts the stage (`:583-589`), and a fourth
/// field is nothing (`:754`).
///
/// * One field is the key with no modifier (`:620-635`), and two are the key
///   and one more than its modifiers, `0` and `1` alike holding none
///   (`:694-718`): both are [`tilde_key`].
/// * Three are a key report, resolved by the function kitty's `u` spelling is
///   ([`kitty_key`], `:746-752`). The first field is overwritten whatever it
///   holds (`:668-674`), so `CSI 28 ; 10 ; 122 ~` is Super+Shift+Z as
///   `CSI 27 ; 10 ; 122 ~` is; and every bit past Meta is masked off there, as
///   upstream masks it (`:186-187`), so the low byte is all it is handed.
///
/// The paste markers are not read here: [`csi`] matches them as bytes first, so
/// `CSI 0200 ~` is the number 200, which is no key, as it is upstream
/// (`digit_count == 3`, `:625-626`).
fn tilde_report(params: &[u8], meta: bool, chord: &mut Option<Chord>) -> Input {
    let ignore = Input::Action(Action::Ignore);
    let mut fields = params.split(|byte| *byte == b';');
    let (Some(key), modifier, code, None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return ignore;
    };
    if key.is_empty() {
        return ignore;
    }
    let field = |field: Option<&[u8]>| field.map_or(Some(0), tilde_field);
    let (Some(key), Some(modifier), Some(keycode)) =
        (tilde_field(key), field(modifier), field(code))
    else {
        return ignore;
    };
    let modifiers = modifier.saturating_sub(1);
    if code.is_some() {
        let [low, _] = modifiers.to_le_bytes();
        *chord = Chord::kitty(u32::from(keycode), low, meta);
        return kitty_key(u32::from(keycode), low, meta);
    }
    *chord = Chord::tilde(key, modifiers, meta);
    tilde_key(key, modifiers)
}

/// One field of a tilde sequence as upstream accumulates it: its digits as a
/// number that stops at 65535 rather than wrapping (`appendCsiDigitSaturating`,
/// `escape_parser.zig:19-23@481104fd`), an empty field `0`, and a field with
/// anything but a digit in it no field at all.
fn tilde_field(field: &[u8]) -> Option<u16> {
    field.iter().try_fold(0u16, |value, byte| {
        byte.is_ascii_digit().then(|| {
            value
                .saturating_mul(10)
                .saturating_add(u16::from(byte - b'0'))
        })
    })
}

/// A tilde key and its modifiers, `0` for none, as upstream's stage after the
/// `;` reads them (`escape_parser.zig:694-718@481104fd`); the bare key is the
/// same reading with none (`:628-635`).
///
/// Delete is upstream's `forwardDeleteKeyAction` over **every** bit of the
/// field (`:698`, `:175-180`): none is Delete, Super kills to the end of the
/// line, Alt or Ctrl deletes the word to the right, and any other bit alone --
/// Shift, Hyper, Meta, Caps Lock, Num Lock, a bit past eight -- is nothing.
///
/// Home and End -- `1` or rxvt's `7`, `4` or rxvt's `8` -- are the bare key with
/// no modifier (`:712-714`), and with any are upstream's move to the line's
/// edge, the draft's under Ctrl, extending a selection under Shift
/// (`escape_parser.zig:699-707`), a lock bit, a bit past eight and Super counted as a modifier
/// like any other and none of them read further: [`Action::DraftStart`] with
/// Ctrl's bit in the field, and [`Action::LineStart`] without it, with
/// Shift's bit remembered (the selection is dropped,
/// COMPOSER-SELECTION-EXTEND). Not [`cursor`]'s rows, which give Super the
/// draft's edge and Alt the bare key (`:79-89`).
///
/// The page keys are the composer's move to a page with any bit held, a lock
/// bit and a bit past eight included (`composerMove(.page_up, ...)`,
/// `escape_parser.zig:708-709`): [`Action::ComposerPageUp`], which the full
/// transcript does not take. With none they are the page key
/// (`escape_parser.zig:715-716`). Shift's selection
/// extension is dropped with the selection, as the arrows drop it
/// ([`cursor`]).
fn tilde_key(key: u16, modifiers: u16) -> Input {
    let held = modifiers != 0;
    let shifted = modifiers & u16::from(SHIFT) != 0;
    let draft = modifiers & u16::from(CTRL) != 0;
    Input::Action(match key {
        1 | 7 if !held => Action::Home,
        1 | 7 if draft => Action::DraftStart { shifted },
        1 | 7 => Action::LineStart { shifted },
        3 => forward_delete(modifiers),
        4 | 8 if !held => Action::End,
        4 | 8 if draft => Action::DraftEnd { shifted },
        4 | 8 => Action::LineEnd { shifted },
        5 if held => Action::ComposerPageUp,
        6 if held => Action::ComposerPageDown,
        5 => Action::PageUp,
        6 => Action::PageDown,
        _ => Action::Ignore,
    })
}

/// Delete under a modifier mask (`forwardDeleteKeyAction`,
/// `escape_parser.zig:175-180@481104fd`), shared by the legacy tilde spelling,
/// which hands it every bit of its field (`:698`), and the keypad's, which
/// hands it what is left once the lock states are masked off (`:187`, `:205`).
fn forward_delete(mods: u16) -> Action {
    if mods & u16::from(SUPER) != 0 {
        Action::KillToEnd
    } else if mods & u16::from(ALT | CTRL) != 0 {
        Action::DeleteWordRight
    } else if mods == 0 {
        Action::Delete
    } else {
        Action::Ignore
    }
}

/// The longest keycode field: seven digits hold every Unicode scalar.
const KEYCODE_DIGITS: usize = 7;

/// A decimal field in the one spelling a terminal emits it in, or `None`:
/// digits only, no leading zero, and at most `most` of them.
///
/// The leading-zero refusal is what makes the reading one-to-one -- `099` and
/// `99` would otherwise be two spellings of one key -- and it refuses `0`
/// itself, which is no key and no modifier.
fn decimal(field: &[u8], most: usize) -> Option<u32> {
    if field.is_empty()
        || field.len() > most
        || field.first() == Some(&b'0')
        || !field.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    Some(
        field
            .iter()
            .fold(0, |value, digit| value * 10 + u32::from(digit - b'0')),
    )
}

/// A key report's modifier field, undone: kitty's `1 + mask` over eight bits --
/// shift, alt, ctrl, super, hyper, meta, caps lock, num lock -- so `1` to
/// `256`, and nothing past it.
fn key_modifiers(field: &[u8]) -> Option<u8> {
    let value = decimal(field, 3)?;
    u8::try_from(value.checked_sub(1)?).ok()
}

// The modifier bits (`escape_parser.zig` at `c1db919`, :61-64).
const SHIFT: u8 = 0x01;
const ALT: u8 = 0x02;
const CTRL: u8 = 0x04;
const SUPER: u8 = 0x08;

// Kitty's functional-key codes this port names (`escape_parser.zig` at
// `c1db919`, :38-60). KP_SEPARATOR, KP_INSERT and KP_BEGIN are absent there
// too: they have no main-row key to behave as.
const KITTY_UP: u32 = 57352;
const KITTY_DOWN: u32 = 57353;
const KP_0: u32 = 57399;
const KP_9: u32 = 57408;
const KP_ENTER: u32 = 57414;
const KP_PAGE_UP: u32 = 57421;
const KP_PAGE_DOWN: u32 = 57422;
const KP_DELETE: u32 = 57426;

/// The character a keypad key types (`escape_parser.zig` at `c1db919`,
/// :121-132).
fn keypad_character(code: u32) -> Option<u8> {
    if (KP_0..=KP_9).contains(&code) {
        return u8::try_from(code - KP_0).ok().map(|digit| b'0' + digit);
    }
    match code {
        57409 => Some(b'.'), // KP_DECIMAL
        57410 => Some(b'/'), // KP_DIVIDE
        57411 => Some(b'*'), // KP_MULTIPLY
        57412 => Some(b'-'), // KP_SUBTRACT
        57413 => Some(b'+'), // KP_ADD
        57415 => Some(b'='), // KP_EQUAL
        _ => None,
    }
}

/// The cursor-key letter a keypad navigation key is (:134-144).
fn keypad_navigation(code: u32) -> Option<u8> {
    match code {
        57419 => Some(b'A'), // KP_UP
        57420 => Some(b'B'), // KP_DOWN
        57418 => Some(b'C'), // KP_RIGHT
        57417 => Some(b'D'), // KP_LEFT
        57423 => Some(b'H'), // KP_HOME
        57424 => Some(b'F'), // KP_END
        _ => None,
    }
}

/// What one key report means: upstream's `kittyUnicodeKeyAction`
/// (`escape_parser.zig:185-266@481104fd`), branch for branch and in its
/// order, because the order is part of the meaning -- Ctrl+Alt+D is
/// `delete_word_right` before Ctrl could turn it into `0x04`, and Ctrl+Super+C
/// is `copy_selection` before Ctrl could turn it into a cancel.
///
/// Every upstream result lands on an action this session already has:
///
/// * a **remapped byte** goes through [`replayed`] -- Ctrl+letter is the
///   letter's control byte and therefore [`control`]'s row for it, and a
///   keypad digit is the digit typed;
/// * a **keypad navigation key** is resolved through [`cursor`], which is this
///   decoder's main-row arrow table -- upstream's own rule that a keypad key
///   behaves as its main-row key (:116-118), read against xfx's main row;
/// * `escape`, `insert_newline`, `undo`/`redo`, `word_left`/`word_right`,
///   `delete_word_left`, `delete_word_right`,
///   `delete_to_line_start`/`delete_to_line_end`, `delete_next` and the bare
///   page keys are [`Action::Escape`], [`Action::InsertNewline`],
///   [`Action::Undo`]/[`Action::Redo`], [`Action::AltB`]/[`Action::AltF`],
///   [`Action::DeleteWordBackward`], [`Action::DeleteWordRight`],
///   [`Action::KillToStart`]/[`Action::KillToEnd`], [`Action::Delete`] and
///   [`Action::PageUp`]/[`Action::PageDown`];
/// * a keypad page key with Shift, Alt, Ctrl or Super held is upstream's
///   `composerMove` to a page (`escape_parser.zig:171@481104fd`),
///   [`Action::ComposerPageUp`]/
///   [`Action::ComposerPageDown`], whose selection extension this composer
///   does not have;
/// * `toggle_full_transcript` -- Ctrl+O and nothing else held (:111-114,
///   :252) -- is [`Action::ToggleTranscript`], and `select_all`,
///   `copy_selection` and `cut_selection` (:223-231) are
///   [`Action::SelectAll`], [`Action::CopySelection`] and
///   [`Action::CutSelection`].
///
/// * a `composerMove` that extends a selection is its move with the selection
///   dropped: Ctrl+Shift on `a`/`e` [`Action::LineStart`]/[`Action::LineEnd`]
///   and on `b`/`f` [`Action::ComposerLeft`]/[`Action::ComposerRight`]
///   (:235-242), Alt+Shift on `b`/`f` the word moves (:244, :248).
///
/// What has no action here is [`Action::Ignore`], each named where it falls:
/// an `o` under any other modifiers (:111-114) and `open_all_sessions` (:253). `toggle_permission_mode` (:254) is
/// [`Action::BackTab`], the key it is spelled with.
///
/// `meta` is upstream's `meta_prefixed`, a report behind a second `ESC`
/// (`escape_parser.zig:552-555@481104fd`), read in the branches that read it
/// and nowhere else -- not Alt's bit: a keypad digit or Shift+Space is not
/// typed (:195, :222), a keypad arrow, Home or End and kitty's own Up and Down
/// are the arrow table's under Alt (:197, :209-214; so Hyper alone on kitty's
/// Up is a paragraph, not nothing), `d` deletes the word on its right whatever
/// else is held (:251), and `o` is nothing (:111-114). Enter with Ctrl is
/// still Enter, through the bare one (:218, :262), and `b` with nothing held
/// is no Alt-b (:243).
fn kitty_key(code: u32, modifiers: u8, meta: bool) -> Input {
    let ignore = Input::Action(Action::Ignore);
    // Caps Lock and Num Lock are states, not modifiers (:186-187).
    let mods = modifiers & 0x3f;
    if code == 27 && mods == 0 {
        return Input::Action(Action::Escape);
    }
    // Hyper and Meta survive the mask, and a keypad key held with either one
    // is not resolved as the keypad at all (:189-191).
    if mods & !(SHIFT | ALT | CTRL | SUPER) == 0 {
        if let Some(byte) = keypad_character(code) {
            // Only a bare or shifted keypad press types (:193-195), and not
            // behind the prefix; anything else falls through to the rest of
            // the table.
            if !meta && mods & !SHIFT == 0 {
                return replayed(byte);
            }
        } else if let Some(letter) = keypad_navigation(code) {
            return Input::Action(cursor(letter, prefixed(mods, meta)));
        } else if code == KP_PAGE_UP || code == KP_PAGE_DOWN {
            // `page_up`/`page_down` with nothing held once the lock bits are
            // off, and a `composerMove` to them with a modifier
            // (`pageKeyAction`, `escape_parser.zig:169-173@481104fd`), which
            // the full transcript does not take.
            let up = code == KP_PAGE_UP;
            return Input::Action(match (up, mods != 0) {
                (true, false) => Action::PageUp,
                (false, false) => Action::PageDown,
                (true, true) => Action::ComposerPageUp,
                (false, true) => Action::ComposerPageDown,
            });
        } else if code == KP_ENTER {
            return kitty_key(13, modifiers, meta);
        } else if code == KP_DELETE {
            // The main-row `ESC[3~` family (:175-180).
            return Input::Action(forward_delete(u16::from(mods)));
        }
    }
    if code == KITTY_UP || code == KITTY_DOWN {
        let letter = if code == KITTY_UP { b'A' } else { b'B' };
        // Upstream's modified arrow table answers every modifier but Hyper and
        // Meta alone, which are `.ignore` (:208-217) -- unless the prefix
        // is Alt's arm for them (:83).
        if !meta && mods != 0 && mods & (SHIFT | ALT | CTRL | SUPER) == 0 {
            return ignore;
        }
        return Input::Action(cursor(letter, prefixed(mods, meta)));
    }
    if code == 13 && mods == CTRL && !meta {
        return replayed(b'\r');
    }
    if code == 13 && mods & (SHIFT | ALT) != 0 {
        return Input::Action(Action::InsertNewline);
    }
    if code == 32 && mods == SHIFT && !meta {
        return replayed(b' ');
    }
    // A letter, either case: the branches below compare the keycode against
    // ASCII, and only `b` and `f` under Alt (:243, :247) are lowercase alone.
    let ascii = u8::try_from(code).ok().filter(u8::is_ascii);
    let is = |wanted: u8| ascii.is_some_and(|byte| byte.to_ascii_lowercase() == wanted);
    if mods & SUPER != 0 {
        // `select_all`, `copy_selection`, `cut_selection` (:223-231), with
        // whatever else is held.
        if is(b'a') {
            return Input::Action(Action::SelectAll);
        }
        if is(b'c') {
            return Input::Action(Action::CopySelection);
        }
        if is(b'x') {
            return Input::Action(Action::CutSelection);
        }
        if is(b'z') {
            return Input::Action(if mods & SHIFT == 0 {
                Action::Undo
            } else {
                Action::Redo
            });
        }
    }
    // Ctrl and Shift on `a`, `b`, `e` or `f`: the `composerMove` to the
    // line's start, a step left, the line's end, a step right, extending a
    // selection (:235-242). The move, the selection dropped, as Shift-Home's
    // and Shift-Left's are ([`cursor`]; COMPOSER-SELECTION-EXTEND).
    if mods & (SHIFT | CTRL) == (SHIFT | CTRL) {
        let held = if is(b'a') {
            Some(Action::LineStart { shifted: true })
        } else if is(b'b') {
            Some(Action::ComposerLeft)
        } else if is(b'e') {
            Some(Action::LineEnd { shifted: true })
        } else if is(b'f') {
            Some(Action::ComposerRight)
        } else {
            None
        };
        if let Some(action) = held {
            return Input::Action(action);
        }
    }
    if mods & ALT != 0 && matches!(ascii, Some(b'b' | b'f')) {
        // With Shift, upstream's word move extending a selection (:244,
        // :248), a composer move: the word move here, the Shift dropped as it
        // is from the arrows ([`cursor`]), until the composer has a selection
        // to extend (COMPOSER-SELECTION-EXTEND). A question's draft drops it
        // upstream too, and its choice does nothing with it
        // (`src/ui/input/runtime.zig:155-197@481104fd`).
        if mods & SHIFT != 0 {
            return Input::Action(if ascii == Some(b'b') {
                Action::WordLeft
            } else {
                Action::WordRight
            });
        }
        // Alt-b and Alt-f are upstream's `.word_left` and `.word_right`
        // (:245, :249), not a composer move: [`Action::AltB`], [`Action::AltF`].
        return Input::Action(if ascii == Some(b'b') {
            Action::AltB
        } else {
            Action::AltF
        });
    }
    // `delete_word_right` (:251), Alt held or the prefix.
    if is(b'd') && (meta || mods & ALT != 0) {
        return Input::Action(Action::DeleteWordRight);
    }
    // `toggle_full_transcript` for Ctrl+O alone, and nothing for an `o` under
    // any other modifiers or behind the prefix (`ctrlOKeyAction`, :111-114,
    // :252).
    if is(b'o') {
        return Input::Action(if mods == CTRL && !meta {
            Action::ToggleTranscript
        } else {
            Action::Ignore
        });
    }
    // `open_all_sessions` (:253).
    if is(b'r') && mods & SUPER != 0 {
        return ignore;
    }
    // `toggle_permission_mode` (:254): Tab with Shift, whatever else is held.
    if code == 9 && mods & SHIFT != 0 {
        return Input::Action(Action::BackTab);
    }
    // Ctrl and a letter or `_` is that key's control byte (:255-259); the
    // low five bits are the arithmetic upstream spells as `- 96` and `- 64`.
    if mods & CTRL != 0 {
        if let Some(byte @ (b'a'..=b'z' | b'A'..=b'Z' | b'_')) = ascii {
            return replayed(byte & 0x1f);
        }
    }
    if code == 127 && mods & SUPER != 0 {
        return Input::Action(Action::KillToStart);
    }
    if code == 127 && mods & (ALT | CTRL) != 0 {
        return Input::Action(Action::DeleteWordBackward);
    }
    match code {
        13 => replayed(b'\r'),
        9 => replayed(b'\t'),
        127 => replayed(0x7f),
        _ => ignore,
    }
}

/// A byte a key report stands for, decoded as though it had been typed:
/// upstream's `remapped_byte`.
///
/// The same closed table [`Decoder::ground`] uses, so the control policy holds
/// here too -- a control byte is [`control`]'s binding or [`Action::Ignore`],
/// and only printable ASCII is ever text.
fn replayed(byte: u8) -> Input {
    match byte {
        0x00..=0x1f | 0x7f => Input::Action(control(byte)),
        0x20..=0x7e => Input::Text(char::from(byte)),
        _ => Input::Action(Action::Ignore),
    }
}

/// The modifier mask a cursor-key sequence carries -- its field less one, `0`
/// for none -- or `None` when its parameters are not a shape a terminal sends
/// a cursor key in.
///
/// Two shapes and no others: nothing at all (`CSI C`), or the literal `1;` and
/// one modifier in `1..=256` (`CSI 1 ; 5 C`): one more than a mask of eight
/// bits, shift, alt, ctrl, super, hyper, meta, caps lock and num lock, as
/// kitty's report counts them ([`key_modifiers`]). Upstream reads the field
/// whatever it holds (`escape_parser.zig:722@481104fd`) and its arrow table
/// only the four bits [`cursor`] reads (`:73-108`), so a lock bit or Hyper
/// beside them changes nothing. A leading zero is the number, as fx's field
/// is (`appendCsiDigitSaturating`, `escape_parser.zig:19-23`), within three
/// digits. `CSI 2 ; 5 C`, `CSI 1 ; 5 ; 9 C`, `CSI 1 ; 5 : 3 C`, a fourth
/// digit and a field past 256 are not cursor keys and do not become
/// movement by being nearly one (`docs/parity.md`).
fn modifier(params: &[u8]) -> Option<u8> {
    if params.is_empty() {
        return Some(0);
    }
    let digits = params.strip_prefix(&b"1;"[..])?;
    if digits.is_empty() || digits.len() > 3 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = digits
        .iter()
        .fold(0u16, |value, digit| value * 10 + u16::from(digit - b'0'));
    u8::try_from(value.checked_sub(1)?).ok()
}

/// The mask a cursor key is read under behind the meta prefix (`meta`):
/// upstream's arrow table reads the prefix beside Alt's bit and nowhere else
/// (`modifiedArrowAction`, `escape_parser.zig:83@481104fd`), so here it is
/// Alt's bit -- Up and Down a paragraph, Left and Right a word, Home and End
/// the plain keys, Super still first ([`cursor`]).
fn prefixed(mask: u8, meta: bool) -> u8 {
    if meta {
        mask | ALT
    } else {
        mask
    }
}

/// What `ESC O <byte>` means: the keys a `CSI` also spells, in the form a
/// terminal in application-cursor mode sends them
/// (`escape_parser.zig:637-660@481104fd`) -- with no modifier, and behind the
/// meta prefix the arrow table's under it (`:640-641`), as a bare `CSI`'s are
/// ([`cursor`], [`prefixed`]).
fn ss3(byte: u8, meta: bool) -> Action {
    match byte {
        b'A' | b'B' | b'C' | b'D' | b'H' | b'F' => cursor(byte, prefixed(0, meta)),
        _ => Action::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `bytes` as one delivery: fed, and then the delivery ended.
    fn decode(bytes: &[u8]) -> Vec<Input> {
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in bytes {
            decoder.feed(*byte, now, &mut out);
        }
        deliver(&mut decoder, &mut out);
        out
    }

    /// Ends a delivery the way the shell does (`super::super::shell::Shell`'s
    /// `end_delivery`): a paste that ended in it is its [`Action::PasteEnd`],
    /// whatever followed its marker.
    fn deliver(decoder: &mut Decoder, out: &mut Vec<Input>) -> Delivery {
        deliver_at(decoder, out, Instant::now())
    }

    /// [`deliver`], with the check that found nothing made at `now`.
    fn deliver_at(decoder: &mut Decoder, out: &mut Vec<Input>, now: Instant) -> Delivery {
        let delivery = decoder.end_delivery(now);
        if let Delivery::Pasted { .. } = delivery {
            out.push(Input::Action(Action::PasteEnd));
        }
        delivery
    }

    /// The terminal then stays quiet for [`Decoder::PASTE_QUIET`], as it does
    /// before a person's next key: a check that long after the last one ends
    /// any quarantine.
    fn quiet(decoder: &mut Decoder, out: &mut Vec<Input>) -> Delivery {
        deliver_at(decoder, out, Instant::now() + Decoder::PASTE_QUIET)
    }

    /// What `csi` decodes a sequence to, for the cases that are an action.
    ///
    /// Shadows the module's own `csi` on purpose: that one returns an
    /// [`Input`] because a key report can be a character, and every case
    /// written against it here is about an action -- so a sequence that typed
    /// a character instead fails loudly rather than comparing unequal to some
    /// action by accident.
    fn csi(params: &[u8], final_byte: u8) -> Action {
        match super::csi(params, final_byte, false, &mut None) {
            Input::Action(action) => action,
            other => panic!("{params:?} {final_byte:?} decoded to {other:?}, not an action"),
        }
    }

    #[test]
    fn m25_backspace_protocols_prioritize_super_then_delete_one_word() {
        for wire in [
            b"\x1b[127;5u".as_slice(),
            b"\x1b[127;5:2u",
            b"\x1b[27;5;127~",
            b"\x1b[127;7u",
        ] {
            assert_eq!(
                decode(wire),
                [Input::Action(Action::DeleteWordBackward)],
                "{wire:?}"
            );
        }
        for wire in [
            b"\x1b[127;9u".as_slice(),
            b"\x1b[127;13u",
            b"\x1b[27;9;127~",
            b"\x15",
        ] {
            assert_eq!(decode(wire), [Input::Action(Action::KillToStart)]);
        }
        assert_eq!(decode(b"\x17"), [Input::Action(Action::DeleteWordLeft)]);
        assert_eq!(decode(b"\x1b[127;5:3u"), [Input::Action(Action::Ignore)]);
    }

    fn m25_keys(wire: &[u8]) -> Vec<KeyReport> {
        let now = Instant::now();
        let mut decoder = Decoder::new();
        let mut events = Vec::new();
        wire.iter()
            .filter_map(|&byte| {
                let before = events.len();
                let key = decoder.feed(byte, now, &mut events);
                if key != KeyReport::default() {
                    assert!(events.len() > before);
                    assert!(matches!(events.last(), Some(Input::Action(_))));
                    Some(key)
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn m25_chords_keep_modifiers_and_ctrl_t_has_a_dedicated_action() {
        for spelling in [
            b"\x14".as_slice(),
            b"\x1b[116;5u",
            b"\x1b[27;5;84~",
            b"\x1b[116;69:2u",
        ] {
            assert_eq!(
                m25_keys(spelling),
                [KeyReport {
                    action: Some(FeatureAction::CycleEffort),
                    chord: Some(Chord {
                        key: Key::Char(b't'),
                        ctrl: true,
                        alt: false,
                        shift: false,
                        super_key: false
                    }),
                }]
            );
        }
        for (wire, key, ctrl, alt, shift, super_key) in [
            (
                b"\x1b[70;10u".as_slice(),
                Key::Char(b'f'),
                false,
                false,
                true,
                true,
            ),
            (b"\x1b[27;9;47~", Key::Char(b'/'), false, false, false, true),
            (b"\x1bQ", Key::Char(b'q'), false, true, true, false),
            (b"\x1b ", Key::Space, false, true, false, false),
            (b"\x1b[1;6D", Key::Left, true, false, true, false),
            (b"\x1b[3;5~", Key::Delete, true, false, false, false),
            (b"\x1b[127;5u", Key::Backspace, true, false, false, false),
            (b"\x1bOP", Key::Function(1), false, false, false, false),
            (b"\x1b[24;3~", Key::Function(12), false, true, false, false),
            (b"\x1b[F", Key::End, false, false, false, false),
            (b"\x03", Key::Char(b'c'), true, false, false, false),
        ] {
            assert_eq!(
                m25_keys(wire),
                [KeyReport {
                    action: None,
                    chord: Some(Chord {
                        key,
                        ctrl,
                        alt,
                        shift,
                        super_key
                    })
                }],
                "{wire:?}"
            );
        }
    }

    #[test]
    fn m25_no_chord_for_paste_typing_releases_prefixes_or_terminal_reports() {
        for wire in [
            b"tT! \t\r\n\x08\x7f\x1c\x1d\x1e\x1f".as_slice(),
            b"\x1b[116;5:3u",
            b"\x1b[116;5:4u",
            b"\x1b[116;2u",
            b"\x1b[116;21u",
            b"\x1b[116;37u",
            b"\x1b\x1b[116;5u",
            b"\x1b\x1b[1;5D",
            b"\x1b\x1bz",
            b"\x1b[200~\x14\x1b[116;5u\x1b[201~\x14",
            b"\x1b]52;c;test\x07\x1b[?997;1n",
            b"\x1b[116;5;1u",
            b"\x1b[116;2560u",
            b"\x1b[9999999;5u",
        ] {
            assert!(m25_keys(wire).is_empty(), "{wire:?}");
        }
        assert_eq!(m25_keys(b"\x03x\x1b[200~\x03\x1b[201~").len(), 1);
    }

    #[test]
    fn m25_stalled_marker_finishes_complete_content_and_discards_its_suffix() {
        let now = Instant::now();
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(&mut decoder, b"\x1b[200~new\x1b[201~\x1b[2", now, &mut out);
        assert_eq!(deliver_at(&mut decoder, &mut out, now), Delivery::Quiet);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, now + Duration::from_millis(999)),
            Delivery::Quiet
        );
        let end = now + Duration::from_secs(1);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, end),
            Delivery::Pasted { dropped: 3 }
        );
        assert_eq!(out, kept_new());
        fed(&mut decoder, b"00~\r", end, &mut out);
        assert_eq!(out, kept_new());
        deliver_at(&mut decoder, &mut out, end);
        deliver_at(&mut decoder, &mut out, end + Decoder::PASTE_QUIET);
        decoder.feed(b'x', end + Decoder::PASTE_QUIET, &mut out);
        assert_eq!(out, kept_new(), "late frame still owns the x");
        let closed = end + Duration::from_secs(2);
        fed(&mut decoder, b"\x1b[201~", closed, &mut out);
        deliver_at(&mut decoder, &mut out, closed);
        deliver_at(&mut decoder, &mut out, closed + Decoder::PASTE_QUIET);
        decoder.feed(b'x', closed + Decoder::PASTE_QUIET, &mut out);
        assert_eq!(out, kept_new_then(&[Input::Text('x')]));
    }

    #[test]
    fn m25_late_continuation_discards_through_its_end_and_a_mismatch_unlocks() {
        for cut in 1..PASTE_START.len() {
            for completes in [true, false] {
                let now = Instant::now();
                let mut decoder = Decoder::new();
                let mut out = Vec::new();
                fed(&mut decoder, b"\x1b[200~new\x1b[201~", now, &mut out);
                fed(&mut decoder, &PASTE_START[..cut], now, &mut out);
                let end = now + Duration::from_secs(1);
                assert_eq!(
                    deliver_at(&mut decoder, &mut out, end),
                    Delivery::Pasted { dropped: cut }
                );
                let late = end + Decoder::PASTE_QUIET;
                deliver_at(&mut decoder, &mut out, late);
                if completes {
                    for &byte in &PASTE_START[cut..] {
                        decoder.feed(byte, late, &mut out);
                        deliver_at(&mut decoder, &mut out, late + Decoder::PASTE_QUIET);
                    }
                    fed(&mut decoder, b"1\r\x14", late, &mut out);
                    deliver_at(&mut decoder, &mut out, late + Duration::from_secs(8));
                    assert!(decoder.quarantined());
                    fed(
                        &mut decoder,
                        b"2\r\x1b[201~\r",
                        late + Duration::from_secs(9),
                        &mut out,
                    );
                } else {
                    fed(&mut decoder, b"x1\r", late, &mut out);
                }
                assert_eq!(out, kept_new(), "cut {cut}, completes {completes}");
                let drained = late + Duration::from_secs(10);
                deliver_at(&mut decoder, &mut out, drained);
                deliver_at(&mut decoder, &mut out, drained + Decoder::PASTE_QUIET);
                assert!(!decoder.quarantined());
                decoder.feed(b'x', drained + Decoder::PASTE_QUIET, &mut out);
                assert_eq!(out, kept_new_then(&[Input::Text('x')]));
            }
        }
    }

    #[test]
    fn m25_adjacent_frames_are_one_delivery_even_when_the_start_is_split() {
        for cut in 1..=PASTE_START.len() {
            let now = Instant::now();
            let mut decoder = Decoder::new();
            let mut out = Vec::new();
            fed(&mut decoder, b"\x1b[200~a\x1b[201~", now, &mut out);
            fed(&mut decoder, &PASTE_START[..cut], now, &mut out);
            assert_eq!(
                deliver_at(&mut decoder, &mut out, now),
                Delivery::Quiet,
                "cut {cut}"
            );
            let later = now + Duration::from_millis(999);
            fed(&mut decoder, &PASTE_START[cut..], later, &mut out);
            fed(
                &mut decoder,
                b"\r\x03\x1b[201~\x1b[200~b\x1b[201~\r",
                later,
                &mut out,
            );
            assert_eq!(
                deliver_at(&mut decoder, &mut out, later),
                Delivery::Pasted { dropped: 1 }
            );
            assert_eq!(
                out,
                [
                    Input::Action(Action::PasteStart),
                    Input::PasteByte(b'a'),
                    Input::PasteByte(b'\r'),
                    Input::PasteByte(3),
                    Input::PasteByte(b'b'),
                    Input::Action(Action::PasteEnd)
                ]
            );
        }
    }

    #[test]
    fn the_two_editing_control_bytes_are_bound_and_ctrl_z_is_not() {
        // `0x1f` undo and `0x19` yank (`shortcuts.zig:23-24,84-85`). Redo has
        // **no** control byte -- upstream's table has no arm for it -- and
        // `0x1a` is not undo: inventing either would bind a key on the strength
        // of what it looks like it should do.
        assert_eq!(control(0x1f), Action::Undo);
        assert_eq!(control(0x19), Action::Yank);
        assert_eq!(control(0x1a), Action::Ignore, "Ctrl-Z is still not undo");
        for byte in 0x00u8..=0x1f {
            assert_ne!(
                control(byte),
                Action::Redo,
                "{byte:#04x} was bound to a redo no control byte spells"
            );
        }
        assert_eq!(
            decode(&[0x1f, 0x19]),
            vec![Input::Action(Action::Undo), Input::Action(Action::Yank),]
        );
    }

    #[test]
    fn super_shift_z_is_redo_in_both_pinned_encodings() {
        // The two families ruling (1) pins, and only those
        // (`runtime.zig:3018,3025`; `escape_parser.zig:42,122-123`). The
        // modifier parameter is xterm's `1 + mask`, so `10` is super | shift and
        // `9` is super alone.
        assert_eq!(csi(b"122;10", b'u'), Action::Redo);
        assert_eq!(csi(b"27;10;122", b'~'), Action::Redo);
        assert_eq!(csi(b"122;9", b'u'), Action::Undo, "super without shift");
        assert_eq!(csi(b"27;9;122", b'~'), Action::Undo);
        assert_eq!(
            csi(b"90;10", b'u'),
            Action::Redo,
            "escape_parser.zig:122 accepts Z"
        );
        assert_eq!(csi(b"90;9", b'u'), Action::Undo);
    }

    #[test]
    fn everything_else_under_the_two_families_is_ignored() {
        // The refusals matter as much as the two acceptances: a decoder that
        // took a spelling no terminal emits would be a decoder that guessed.
        assert_eq!(
            csi(b"122;1", b'u'),
            Action::Ignore,
            "no super bit is not a redo"
        );
        assert_eq!(
            csi(b"122;5", b'u'),
            Action::Ignore,
            "ctrl is not super: Ctrl-Z, which binds nothing"
        );
        assert_eq!(
            csi(b"122;010", b'u'),
            Action::Ignore,
            "spellings no terminal emits"
        );
        assert_eq!(csi(b"0122;10", b'u'), Action::Ignore);
        assert_eq!(
            csi(b"122;17", b'u'),
            Action::Ignore,
            "hyper alone is not super"
        );
        assert_eq!(
            csi(b"122;257", b'u'),
            Action::Ignore,
            "past the modifier range"
        );
        assert_eq!(
            csi(b"122;0", b'u'),
            Action::Ignore,
            "a modifier is 1 + a mask"
        );
        assert_eq!(csi(b"121;10", b'u'), Action::Ignore, "y is not z");
        assert_eq!(csi(b"122", b'u'), Action::Ignore, "a bare z binds nothing");
        assert_eq!(csi(b"122;10;3", b'u'), Action::Ignore, "a third parameter");
        assert_eq!(csi(b"", b'u'), Action::Ignore);
        assert_eq!(csi(b"27;10;121", b'~'), Action::Ignore, "y is not z");
        // The tilde spelling's first field is overwritten upstream
        // (`escape_parser.zig:668-674`, `:746-752@481104fd`), so `28` there
        // is the same report as `27`.
        assert_eq!(
            csi(b"28;10;122", b'~'),
            Action::Redo,
            "the first field is overwritten"
        );
        assert_eq!(csi(b"27;10", b'~'), Action::Ignore, "no keycode");
        assert_eq!(
            csi(b"27;10;122;1", b'~'),
            Action::Ignore,
            "a fourth parameter"
        );
        // And the tilde keys and the paste markers still decode under the
        // same final byte.
        assert_eq!(csi(b"1", b'~'), Action::Home);
        assert_eq!(csi(b"3", b'~'), Action::Delete);
        assert_eq!(csi(b"4", b'~'), Action::End);
        assert_eq!(csi(b"200", b'~'), Action::PasteStart);
        assert_eq!(csi(b"201", b'~'), Action::PasteEnd);
    }

    #[test]
    fn captured_ctrl_c_d_u_tilde_chords_decode_to_the_bound_control_actions() {
        // A real terminal (WezTerm, `enable_kitty_keyboard` on) was captured
        // sending Ctrl-C, Ctrl-D and Ctrl-U as `ESC[27;5;<code>~`, modifier
        // `5` being ctrl alone -- driven through the terminal's own `SendKey`
        // action, not a physical keypress, and logged raw in
        // `.prd/tui-phase3/loop.md:441` (R125). `control` is where each
        // letter is already bound; this is the literal captured spelling,
        // replayed straight into `csi`.
        assert_eq!(csi(b"27;5;99", b'~'), Action::Cancel, "captured Ctrl-C");
        assert_eq!(csi(b"27;5;100", b'~'), Action::Eof, "captured Ctrl-D");
        assert_eq!(
            csi(b"27;5;117", b'~'),
            Action::KillToStart,
            "captured Ctrl-U"
        );
    }

    #[test]
    fn a_ctrl_letter_is_upstreams_table_in_a_strict_spelling() {
        // Bounded on every axis, not just the three captured letters. (The
        // name is older than TILDE-EMPTY-MODIFIER: the tilde report's fields
        // are upstream's numbers now, so "strict" is the table, not the
        // spelling.)

        // The modifier parameter is `1 + mask` (shift 1, alt 2, ctrl 4,
        // super 8), and what a combination means is upstream's
        // `kittyUnicodeKeyAction` (`escape_parser.zig` at `c1db919`,
        // :185-266): `2` is shift alone and `3` alt alone, neither of which
        // makes `c` anything; `13` is ctrl *and* super, which upstream reads
        // as `copy_selection` before Ctrl is consulted (:226-228).
        assert_eq!(csi(b"27;2;99", b'~'), Action::Ignore, "shift is not ctrl");
        assert_eq!(csi(b"27;3;99", b'~'), Action::Ignore, "alt is not ctrl");
        assert_eq!(
            csi(b"27;13;99", b'~'),
            Action::CopySelection,
            "ctrl+super+c is copy_selection, ahead of Ctrl"
        );
        assert_eq!(csi(b"27;1;99", b'~'), Action::Ignore, "no modifier at all");

        // A letter `control` does not bind stays `Ignore`, the same answer
        // `control` itself gives -- this does not invent a binding `control`
        // refused.
        assert_eq!(
            csi(b"27;5;103", b'~'),
            Action::Ignore,
            "g has no control byte"
        );
        assert_eq!(
            csi(b"27;5;122", b'~'),
            Action::Ignore,
            "Ctrl-Z is still not undo"
        );

        // `Ctrl-_` is Undo in both spellings: herdr was captured sending its
        // `u` spelling (`ESC[95;5u`), and upstream resolves the two spellings
        // with the one function (`escape_parser.zig` at `c1db919`, :256), so
        // the tilde spelling cannot stay refused while the other is bound.
        assert_eq!(csi(b"27;5;95", b'~'), Action::Undo, "Ctrl-_ is undo");

        // Ctrl-C's code in the spellings upstream reads as the number 99 is
        // Ctrl-C: a leading zero, one or two, is folded into the number
        // (`appendCsiDigitSaturating`, `escape_parser.zig:19-23`, `:741-744
        // @481104fd`). A trailing digit (`990`) is a different number, no
        // code at all is `0`, and Kitty's colon-separated event-qualifier
        // suffix for a release or a repeat (`99:2`) is no digit, which ends
        // the report (`:754`): none of these is mistaken for a prefix or an
        // extension of the real code.
        assert_eq!(
            csi(b"27;5;099", b'~'),
            Action::Cancel,
            "a leading zero is the number"
        );
        assert_eq!(
            csi(b"27;5;0099", b'~'),
            Action::Cancel,
            "two leading zeros are the number"
        );
        assert_eq!(
            csi(b"27;5;990", b'~'),
            Action::Ignore,
            "a trailing digit is a different code"
        );
        assert_eq!(csi(b"27;5;", b'~'), Action::Ignore, "no code at all");
        assert_eq!(
            csi(b"27;5;99:2", b'~'),
            Action::Ignore,
            "a release/repeat event-qualifier suffix, not a plain code"
        );

        // A fourth field is refused the same way it already is for Super+Z
        // (`everything_else_under_the_two_families_is_ignored`), because the
        // shape check is `tilde_report`'s, ahead of the key lookup.
        assert_eq!(csi(b"27;5;99;1", b'~'), Action::Ignore, "a fourth field");

        // The `u` spelling of the same key is the same key: herdr's
        // libghostty encoder sends Ctrl-C as exactly these bytes
        // (`.prd/tui-phase3/receipts/2026-10-06-herdr-csi-u-keys.md`), and
        // upstream routes both spellings through one function
        // (`escape_parser.zig` at `c1db919`, :686-692 and :746-752).
        assert_eq!(
            csi(b"99;5", b'u'),
            Action::Cancel,
            "the u spelling of Ctrl-C is Ctrl-C"
        );
        // And the grammar is as strict under `u` as under `~`.
        assert_eq!(csi(b"099;5", b'u'), Action::Ignore, "a leading zero");
        assert_eq!(csi(b"99;05", b'u'), Action::Ignore, "a leading zero");
        assert_eq!(csi(b"99;5;1", b'u'), Action::Ignore, "a third field");
        assert_eq!(csi(b"99;", b'u'), Action::Ignore, "an empty modifier");
    }

    /// The herdr receipt, row for row: the key that was sent, the bytes that
    /// arrived, and the action they have to decode to.
    ///
    /// The bytes are the receipt's, literal for literal
    /// (`.prd/tui-phase3/receipts/2026-10-06-herdr-csi-u-keys.md`: herdr 0.9.3,
    /// libghostty-vt's key encoder, kitty flag 1 negotiated). The action is what
    /// upstream's `kittyUnicodeKeyAction` (`escape_parser.zig` at `c1db919`,
    /// :185-266) resolves the key to, carried onto the action xfx already has
    /// for it. The receipt's last row -- Home, End and Delete -- has no bytes:
    /// herdr refused those key names, so nothing was captured for them.
    const HERDR_RECEIPT: &[(&str, &[u8], Action)] = &[
        ("ctrl+c", b"\x1b[99;5u", Action::Cancel),
        ("ctrl+d", b"\x1b[100;5u", Action::Eof),
        ("ctrl+u", b"\x1b[117;5u", Action::KillToStart),
        ("esc", b"\x1b[27u", Action::Escape),
        ("enter", b"\x0d", Action::Submit),
        ("tab", b"\x09", Action::Tab),
        ("backspace", b"\x7f", Action::Backspace),
        ("alt+enter", b"\x1b[13;3u", Action::InsertNewline),
        ("ctrl+a", b"\x1b[97;5u", Action::Home),
        ("ctrl+e", b"\x1b[101;5u", Action::End),
        ("ctrl+k", b"\x1b[107;5u", Action::ControlK),
        ("ctrl+w", b"\x1b[119;5u", Action::DeleteWordLeft),
        ("ctrl+y", b"\x1b[121;5u", Action::Yank),
        ("ctrl+p", b"\x1b[112;5u", Action::ControlP),
        ("ctrl+n", b"\x1b[110;5u", Action::HistoryNext),
        ("up", b"\x1b[A", Action::Up),
        ("down", b"\x1b[B", Action::Down),
        ("left", b"\x1b[D", Action::Left),
        ("right", b"\x1b[C", Action::Right),
        // `toggle_permission_mode` (:254), which is Shift-Tab's action.
        ("shift+tab", b"\x1b[9;2u", Action::BackTab),
        ("super+z", b"\x1b[122;9u", Action::Undo),
        ("super+shift+z", b"\x1b[122;10u", Action::Redo),
        // Ctrl-B and Ctrl-F are their control bytes, which an approval's
        // choice, a question's choice and the full transcript tell apart
        // from the arrows ([`Action::ComposerLeft`]).
        ("ctrl+b", b"\x1b[98;5u", Action::ComposerLeft),
        ("ctrl+f", b"\x1b[102;5u", Action::ComposerRight),
        ("ctrl+h", b"\x1b[104;5u", Action::Backspace),
        ("ctrl+i", b"\x1b[105;5u", Action::Tab),
        ("ctrl+j", b"\x1b[106;5u", Action::ControlJ),
        ("ctrl+l", b"\x1b[108;5u", Action::Redraw),
        ("ctrl+m", b"\x1b[109;5u", Action::Submit),
        ("ctrl+_", b"\x1b[95;5u", Action::Undo),
        // Upstream remaps only `_` and the letters under Ctrl (:255-259), so
        // these two fall through to its final `.ignore` (:265).
        ("ctrl+/", b"\x1b[47;5u", Action::Ignore),
        ("ctrl+-", b"\x1b[45;5u", Action::Ignore),
        ("alt+backspace", b"\x1b[127;3u", Action::DeleteWordBackward),
        ("alt+left", b"\x1b[1;3D", Action::WordLeft),
        ("alt+right", b"\x1b[1;3C", Action::WordRight),
        ("ctrl+left", b"\x1b[1;5D", Action::WordLeft),
        ("ctrl+right", b"\x1b[1;5C", Action::WordRight),
        ("shift+enter", b"\x1b[13;2u", Action::InsertNewline),
        ("ctrl+enter", b"\x1b[13;5u", Action::Submit),
        // Upstream's `.word_left` and `.word_right` (:243-250@481104fd),
        // which xfx's choices read apart from the modified arrows above.
        ("alt+b", b"\x1b[98;3u", Action::AltB),
        ("alt+f", b"\x1b[102;3u", Action::AltF),
    ];

    #[test]
    fn every_key_the_herdr_receipt_captured_decodes_to_its_binding() {
        // Every row is checked before anything is asserted, so a failure names
        // all the keys that are wrong rather than the first one.
        let wrong: Vec<String> = HERDR_RECEIPT
            .iter()
            .filter_map(|(key, bytes, action)| {
                let got = decode(bytes);
                (got != vec![Input::Action(*action)])
                    .then(|| format!("{key} {bytes:?}: wanted {action:?}, got {got:?}"))
            })
            .collect();
        assert!(
            wrong.is_empty(),
            "{} of {} receipt rows decode wrongly:\n{}",
            wrong.len(),
            HERDR_RECEIPT.len(),
            wrong.join("\n")
        );
    }

    #[test]
    fn a_kitty_event_type_acts_on_press_and_repeat_and_never_on_release() {
        // `escape_parser.zig` at `c1db919`, :676-684 and :756-780: a colon
        // after the modifier carries the event type, and only a press (1) or
        // a repeat (2) is a keystroke -- a release must not close a panel or
        // move the caret. `ef1d0d0` took the colon on keycode 27 alone (:570);
        // `c1db919` takes it on every `u` report, which is what is ported.
        assert_eq!(
            decode(b"\x1b[27;1:1u"),
            vec![Input::Action(Action::Escape)],
            "an Escape press"
        );
        assert_eq!(
            decode(b"\x1b[27;1:2u"),
            vec![Input::Action(Action::Escape)],
            "an Escape repeat"
        );
        assert_eq!(
            decode(b"\x1b[27;1:3u"),
            vec![Input::Action(Action::Ignore)],
            "an Escape release"
        );
        assert_eq!(
            decode(b"\x1b[99;5:1u"),
            vec![Input::Action(Action::Cancel)],
            "a Ctrl-C press"
        );
        assert_eq!(
            decode(b"\x1b[99;5:3u"),
            vec![Input::Action(Action::Ignore)],
            "a Ctrl-C release"
        );
        // The same strict grammar as every other field: one canonical
        // spelling, under `u` only, and nothing after it.
        for stream in [
            &b"\x1b[27;1:01u"[..],
            b"\x1b[27;1:u",
            b"\x1b[27;1:1:1u",
            b"\x1b[27;1:1;1u",
            b"\x1b[27;:1u",
            b"\x1b[27:1;1u",
            b"\x1b[27;1:1~",
            b"\x1b[27;1;27:1~",
        ] {
            assert_eq!(
                decode(stream),
                vec![Input::Action(Action::Ignore)],
                "{stream:?}"
            );
        }
    }

    #[test]
    fn the_lock_bits_are_not_modifiers() {
        // `escape_parser.zig` at `c1db919`, :186-187: Caps Lock (64) and Num
        // Lock (128) are states, not modifiers, so Ctrl-C with either lit is
        // still Ctrl-C and a bare Escape with Caps Lock on is still Escape.
        assert_eq!(
            decode(b"\x1b[99;69u"),
            vec![Input::Action(Action::Cancel)],
            "ctrl + caps lock"
        );
        assert_eq!(
            decode(b"\x1b[99;133u"),
            vec![Input::Action(Action::Cancel)],
            "ctrl + num lock"
        );
        assert_eq!(
            decode(b"\x1b[27;65u"),
            vec![Input::Action(Action::Escape)],
            "caps lock alone"
        );
        assert_eq!(
            decode(b"\x1b[27;5;99~"),
            decode(b"\x1b[27;69;99~"),
            "the tilde spelling strips them too"
        );
        // Eight modifier bits and no more: `1 + 255` is the largest modifier
        // field a terminal can send.
        assert_eq!(
            decode(b"\x1b[99;257u"),
            vec![Input::Action(Action::Ignore)],
            "past eight bits"
        );
        assert_eq!(
            decode(b"\x1b[99;0u"),
            vec![Input::Action(Action::Ignore)],
            "a modifier is 1 + a mask"
        );
    }

    #[test]
    fn a_u_form_key_split_across_reads_decodes_once() {
        // One byte per feed, with the loop's tick between them: the shape a
        // terminal under load really delivers a key report in.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[100;5u" {
            decoder.feed(*byte, now, &mut out);
            decoder.flush(now, &mut out);
        }
        assert_eq!(out, vec![Input::Action(Action::Eof)]);
    }

    #[test]
    fn the_keypad_decodes_as_the_main_row_it_mirrors() {
        // `escape_parser.zig` at `c1db919`, :116-118 and :185-207: a keypad key
        // behaves as its main-row equivalent. The main row here is this
        // decoder's own cursor-key table, so a keypad arrow with Shift is the
        // plain move the main-row arrow is (`csi`'s cursor-key arm) rather
        // than a selection this session does not have.
        for (bytes, expected) in [
            (&b"\x1b[57399u"[..], Input::Text('0')),
            (b"\x1b[57408u", Input::Text('9')),
            (b"\x1b[57409u", Input::Text('.')),
            (b"\x1b[57413;2u", Input::Text('+')),
            (b"\x1b[57415u", Input::Text('=')),
            // Only a bare or shifted keypad press types (:193-195).
            (b"\x1b[57399;5u", Input::Action(Action::Ignore)),
            (b"\x1b[57417u", Input::Action(Action::Left)),
            (b"\x1b[57418;5u", Input::Action(Action::WordRight)),
            (b"\x1b[57419;2u", Input::Action(Action::SelectUp)),
            (b"\x1b[57423u", Input::Action(Action::Home)),
            (b"\x1b[57424u", Input::Action(Action::End)),
            (b"\x1b[57414u", Input::Action(Action::Submit)),
            (b"\x1b[57414;2u", Input::Action(Action::InsertNewline)),
            (b"\x1b[57414;5u", Input::Action(Action::Submit)),
            (b"\x1b[57426u", Input::Action(Action::Delete)),
            (b"\x1b[57426;9u", Input::Action(Action::KillToEnd)),
            (b"\x1b[57352u", Input::Action(Action::Up)),
            // Ctrl on kitty's arrow is a composer move an approval leaves
            // alone (`escape_parser.zig:208-214@481104fd`).
            (b"\x1b[57353;5u", Input::Action(Action::ComposerDown)),
            // Shift+Space types the space (:222).
            (b"\x1b[32;2u", Input::Text(' ')),
            // Hyper (16) is not a keypad modifier (:189-191), so it falls
            // through to `.ignore`.
            (b"\x1b[57399;17u", Input::Action(Action::Ignore)),
        ] {
            assert_eq!(decode(bytes), vec![expected], "{bytes:?}");
        }
    }

    #[test]
    fn ctrl_shift_a_b_e_f_are_upstreams_moves_the_selection_dropped() {
        // Ctrl and Shift held on `a`, `b`, `e` or `f`, either case, are
        // `composerMove(.line_start/.character_left/.line_end/.character_right,
        // mods)` (`escape_parser.zig:235-242@481104fd`), the selection
        // extended. Here the move with the selection dropped, as Shift-Home
        // and Shift-Left are (`cursor`; COMPOSER-SELECTION-EXTEND): the line's
        // start, the step left, the line's end, the step right. Alt or Super
        // held too is the same arm; Super with `a` is `select_all` first
        // (`:223-225`). xterm's `modifyOtherKeys` spelling reaches the same
        // resolver (`:746-752`). Ignored before COMPOSER-SUPER-ARROWS round 2.
        let start = Action::LineStart { shifted: true };
        let end = Action::LineEnd { shifted: true };
        for (bytes, expected) in [
            (&b"\x1b[97;6u"[..], start),
            (b"\x1b[65;6u", start),
            (b"\x1b[98;6u", Action::ComposerLeft),
            (b"\x1b[101;6u", end),
            (b"\x1b[102;6u", Action::ComposerRight),
            (b"\x1b[70;6u", Action::ComposerRight),
            (b"\x1b[27;6;97~", start),
            (b"\x1b[27;6;101~", end),
            (b"\x1b[97;8u", start),
            (b"\x1b[98;14u", Action::ComposerLeft),
            (b"\x1b[101;70u", end),
            (b"\x1b[97;14u", Action::SelectAll),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(expected)], "{bytes:?}");
        }
        // Ctrl alone is the letter's control byte, and Shift alone the letter.
        assert_eq!(decode(b"\x1b[97;5u"), vec![Input::Action(Action::Home)]);
        assert_eq!(
            decode(b"\x1b[98;5u"),
            vec![Input::Action(Action::ComposerLeft)]
        );
    }

    #[test]
    fn what_upstream_resolves_to_a_key_xfx_does_not_have_is_ignored() {
        // Each of these is a real upstream result (`escape_parser.zig` at
        // `c1db919`) with no action in this session's vocabulary, and none is
        // invented for it.
        for (bytes, upstream) in [
            (
                &b"\x1b[111;6u"[..],
                "ctrlOKeyAction with Shift beside Ctrl :111-114",
            ),
            (b"\x1b[111;3u", "ctrlOKeyAction with Alt :111-114"),
            (b"\x1b[114;9u", "open_all_sessions :253"),
            (b"\x1b[57426;2u", "forward delete with Shift :179"),
            (b"\x1b[3;2~", "main-row Delete with Shift alone :179, :697"),
            (b"\x1b[57352;17u", "kitty Up with Hyper alone :214"),
        ] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(Action::Ignore)],
                "{bytes:?} ({upstream})"
            );
        }
    }

    #[test]
    fn alt_b_is_its_own_action_and_the_modified_left_arrows_are_word_left() {
        // Upstream's `.word_left` is Alt-b's alone (`escape_parser.zig:243-246`,
        // `:528-533@481104fd`; kitty and xterm's report share the keycode
        // table); Ctrl-Left and Alt-Left are a composer move (`:83-92`). A
        // question's choice and an approval's read the two apart
        // ([`Action::AltB`]).
        for (bytes, spelling) in [
            (&b"\x1bb"[..], "ESC b"),
            (b"\x1b[98;3u", "kitty"),
            (b"\x1b[27;3;98~", "modifyOtherKeys"),
        ] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(Action::AltB)],
                "{spelling}"
            );
        }
        for bytes in [
            &b"\x1b[1;3D"[..],
            b"\x1b[1;5D",
            b"\x1b[1;7D",
            b"\x1b[57417;5u",
        ] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(Action::WordLeft)],
                "{bytes:?}"
            );
        }
        // With Shift, upstream's word move extending a selection
        // (`composerMove(.word_left, mods)`, :244, :248): the word move here,
        // the Shift dropped as it is from the arrows, until the composer has
        // a selection to extend (COMPOSER-SELECTION-EXTEND). A question's
        // draft drops it too (`src/ui/input/runtime.zig:155-197@481104fd`).
        for (bytes, action) in [
            (&b"\x1b[98;4u"[..], Action::WordLeft),
            (b"\x1b[27;4;98~", Action::WordLeft),
            (b"\x1b[102;4u", Action::WordRight),
            (b"\x1b[27;4;102~", Action::WordRight),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(action)], "{bytes:?}");
        }
    }

    #[test]
    fn alt_f_and_the_composer_spellings_of_the_arrows_are_their_own_actions() {
        // An approval's choice moves on `.cursor_left/right` and
        // `.word_left/right` alone (`input_approval_runtime.zig:90-128
        // @481104fd`). `.word_right` is Alt-f's (`escape_parser.zig:247-250`,
        // `:534-539`); `.cursor_left/right` is the bare arrow in every
        // encoding (`plainNavigationAction`, `:146-167`) -- and Shift and
        // Ctrl-B/F are a composer move or a raw byte (`:73-108`,
        // `shortcuts.zig:15-16`), which the choice leaves alone. Super is
        // the move to the line's edge, whatever else is held
        // (`escape_parser.zig:74-78`).
        for bytes in [&b"\x1bf"[..], b"\x1b[102;3u", b"\x1b[27;3;102~"] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(Action::AltF)],
                "{bytes:?}"
            );
        }
        for (bytes, action) in [
            (&b"\x1b[D"[..], Action::Left),
            (b"\x1bOD", Action::Left),
            (b"\x1b[1;1D", Action::Left),
            (b"\x1b[57417u", Action::Left),
            (b"\x1b[C", Action::Right),
            (b"\x1b[57418u", Action::Right),
            (b"\x1b[1;2D", Action::ComposerLeft),
            (b"\x1b[1;9D", Action::LineStart { shifted: false }),
            (b"\x1b[1;10D", Action::LineStart { shifted: true }),
            (b"\x1b[57417;2u", Action::ComposerLeft),
            (&[0x02], Action::ComposerLeft),
            (b"\x1b[98;5u", Action::ComposerLeft),
            (b"\x1b[1;2C", Action::ComposerRight),
            (b"\x1b[1;9C", Action::LineEnd { shifted: false }),
            (b"\x1b[57418;9u", Action::LineEnd { shifted: false }),
            (&[0x06], Action::ComposerRight),
            (b"\x1b[102;5u", Action::ComposerRight),
            (b"\x1b[1;3C", Action::WordRight),
            (b"\x1b[1;5C", Action::WordRight),
            (b"\x1b[1;6D", Action::WordLeft),
            // Super with Alt: Super's arm first (`escape_parser.zig:74-78`),
            // the line's start.
            (b"\x1b[1;11D", Action::LineStart { shifted: false }),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(action)], "{bytes:?}");
        }
    }

    #[test]
    fn the_forward_word_delete_and_the_page_keys_decode_in_every_spelling() {
        // Each is a real upstream result (`escape_parser.zig` at `c1db919`)
        // that has an action here now.
        for (bytes, action, upstream) in [
            (&b"\x1bd"[..], Action::DeleteWordRight, "ESC d :541-546"),
            (b"\x1bb", Action::AltB, "ESC b :529-534"),
            (b"\x1bf", Action::AltF, "ESC f :535-540"),
            (b"\x1b[100;3u", Action::DeleteWordRight, "kitty Alt-d :251"),
            (
                b"\x1b[100;7u",
                Action::DeleteWordRight,
                "kitty Ctrl+Alt-d, ahead of Ctrl-D :251",
            ),
            (b"\x1b[3;3~", Action::DeleteWordRight, "Alt-Delete :175-180"),
            (
                b"\x1b[3;5~",
                Action::DeleteWordRight,
                "Ctrl-Delete :175-180",
            ),
            (b"\x1b[3;9~", Action::KillToEnd, "Super-Delete :175-180"),
            (
                b"\x1b[57426;5u",
                Action::DeleteWordRight,
                "keypad Delete :178",
            ),
            (b"\x1b[5~", Action::PageUp, "page_up :632"),
            (b"\x1b[6~", Action::PageDown, "page_down :633"),
            (
                b"\x1b[5;5~",
                Action::ComposerPageUp,
                "composerMove page_up escape_parser.zig:708@481104fd",
            ),
            (
                b"\x1b[6;2~",
                Action::ComposerPageDown,
                "composerMove page_down :709",
            ),
            (b"\x1b[57421u", Action::PageUp, "keypad page_up :169-173"),
            (
                b"\x1b[57422;5u",
                Action::ComposerPageDown,
                "composerMove page_down :171",
            ),
            (
                b"\x0a",
                Action::ControlJ,
                "C-j :1220-1235 of app_input_runtime",
            ),
            (b"\x0b", Action::ControlK, "C-k, the same"),
        ] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(action)],
                "{bytes:?} ({upstream})"
            );
        }
        // Upper case is not the binding, as upstream reads it.
        assert_eq!(decode(b"\x1bB"), vec![Input::Action(Action::Ignore)]);
        assert_eq!(decode(b"\x1bD"), vec![Input::Action(Action::Ignore)]);
    }

    /// The modifier fields the tilde Home and End are tried with: one held key
    /// of each kind, two and four at once, and the bits past Super, which
    /// upstream's tilde stage counts as a modifier too (`modifiers != 0`,
    /// `escape_parser.zig:699@481104fd`) -- each with whether it is the
    /// draft's edge (Ctrl's bit in the field, `:701`, `:705`; Super is no bit
    /// it reads) and whether Shift's bit is (`composerMove`, `:66-71`).
    const TILDE_MODIFIERS: [(&str, &str, bool, bool); 9] = [
        ("2", "Shift", false, true),
        ("3", "Alt", false, false),
        ("5", "Ctrl", true, false),
        ("9", "Super", false, false),
        ("6", "Ctrl+Shift", true, true),
        ("13", "Ctrl+Super", true, false),
        ("16", "Shift+Alt+Ctrl+Super", true, true),
        ("17", "Hyper", false, false),
        ("65", "Caps Lock", false, false),
    ];

    /// Home (`start`) or End as a move to the draft's edge or the line's.
    fn edge(start: bool, draft: bool, shifted: bool) -> Action {
        match (start, draft) {
            (true, true) => Action::DraftStart { shifted },
            (false, true) => Action::DraftEnd { shifted },
            (true, false) => Action::LineStart { shifted },
            (false, false) => Action::LineEnd { shifted },
        }
    }

    /// `CSI <key> ~`, or `CSI <key> ; <modifier> ~`, as one delivery.
    fn tilde(key: &str, modifier: Option<&str>) -> Vec<Input> {
        let bytes = match modifier {
            None => format!("\x1b[{key}~"),
            Some(modifier) => format!("\x1b[{key};{modifier}~"),
        };
        decode(bytes.as_bytes())
    }

    /// Every modified spelling of one tilde Home (`start`) or End is upstream's
    /// move ([`TILDE_MODIFIERS`]), and its `; 1` spelling is the bare key: a
    /// modifier field that holds no modifier, which upstream reads as the bare
    /// key (`escape_parser.zig:696`, `:712-718@481104fd`;
    /// `a_modifier_field_of_1_is_the_bare_tilde_key`).
    fn assert_modified_tilde(key: &str, start: bool) {
        for (modifier, held, draft, shifted) in TILDE_MODIFIERS {
            assert_eq!(
                tilde(key, Some(modifier)),
                vec![Input::Action(edge(start, draft, shifted))],
                "CSI {key} ; {modifier} ~ ({held})"
            );
        }
        let bare = if start { Action::Home } else { Action::End };
        assert_eq!(
            tilde(key, Some("1")),
            vec![Input::Action(bare)],
            "CSI {key} ; 1 ~"
        );
    }

    #[test]
    fn rxvts_home_csi_7_tilde_is_home() {
        // `1, 7 => .home` (`escape_parser.zig:628-629@481104fd`), the spelling
        // rxvt sends for Home; fx's own test pins it
        // (`src/ui/input/runtime.zig:4774-4779@481104fd`).
        assert_eq!(tilde("7", None), vec![Input::Action(Action::Home)]);
    }

    #[test]
    fn rxvts_end_csi_8_tilde_is_end() {
        // `4, 8 => .end` (`escape_parser.zig:631@481104fd`).
        assert_eq!(tilde("8", None), vec![Input::Action(Action::End)]);
    }

    #[test]
    fn home_with_a_modifier_csi_1_mod_tilde_is_the_line_or_the_drafts_start() {
        // `1, 7 => composerMove(... .draft_start else .line_start, modifiers)`
        // (`escape_parser.zig:699-703@481104fd`): the line's start, the
        // draft's under Ctrl, a selection under Shift. Not [`cursor`]'s H row,
        // where Super is the draft's start and Alt the bare key (`:79`, `:83-89`).
        // Before COMPOSER-SUPER-ARROWS, Home whatever was held.
        assert_modified_tilde("1", true);
    }

    #[test]
    fn end_with_a_modifier_csi_4_mod_tilde_is_the_line_or_the_drafts_end() {
        // `4, 8 => composerMove(... .draft_end else .line_end, modifiers)`
        // (`escape_parser.zig:704-707@481104fd`).
        assert_modified_tilde("4", false);
    }

    #[test]
    fn rxvts_home_with_a_modifier_csi_7_mod_tilde_is_the_line_or_the_drafts_start() {
        // The same arm as `1` (`escape_parser.zig:700@481104fd`).
        assert_modified_tilde("7", true);
    }

    #[test]
    fn rxvts_end_with_a_modifier_csi_8_mod_tilde_is_the_line_or_the_drafts_end() {
        // The same arm as `4` (`escape_parser.zig:704@481104fd`).
        assert_modified_tilde("8", false);
    }

    #[test]
    fn every_modifier_field_on_the_tilde_home_and_end_is_upstreams_move() {
        // `TILDE_MODIFIERS` names the cases that say what is meant; this walks
        // the fields around them. Upstream's field is a number that saturates
        // at 65535 (`appendCsiDigitSaturating`, `escape_parser.zig:19-23
        // @481104fd`), `0` and `1` hold no modifier and are the bare key
        // (`:696`, `:712-714`), and anything else is the move (`:699-707`):
        // the draft's edge with Ctrl's bit (4) in one less than the field, the
        // line's without it, Shift's bit (1) remembered -- past eight bits and
        // past sixteen alike. Before COMPOSER-SUPER-ARROWS every field was the
        // key.
        let want = |start: bool, field: u32| {
            let held = field.min(65535).saturating_sub(1);
            match held {
                0 if start => Action::Home,
                0 => Action::End,
                _ => edge(start, held & 4 != 0, held & 1 != 0),
            }
        };
        for (key, start) in [("1", true), ("4", false), ("7", true), ("8", false)] {
            for field in 0..=1024 {
                assert_eq!(
                    tilde(key, Some(&field.to_string())),
                    vec![Input::Action(want(start, field))],
                    "CSI {key} ; {field} ~"
                );
            }
            for (field, number) in [
                ("", 0),
                ("65535", 65535),
                ("65536", 65536),
                ("99999", 99999),
                ("4294967297", 65535),
            ] {
                assert_eq!(
                    tilde(key, Some(field)),
                    vec![Input::Action(want(start, number))],
                    "CSI {key} ; {field} ~"
                );
            }
        }
        // Read off the table above: Ctrl alone (6, 1+5) and Super alone (9,
        // 1+8) are the draft's and the line's start, and the saturated field
        // (65534, every bit but Shift's) the draft's.
        assert_eq!(want(true, 6), Action::DraftStart { shifted: true });
        assert_eq!(want(true, 9), Action::LineStart { shifted: false });
        assert_eq!(want(false, 65535), Action::DraftEnd { shifted: false });
    }

    /// Each tilde key with the action its bare spelling has: upstream's
    /// `1, 7 => .home`, `3 => .delete_next`, `4, 8 => .end`, `5 => .page_up`
    /// and `6 => .page_down` (`escape_parser.zig:628-635`, `:712-718
    /// @481104fd`; Delete's `forwardDeleteKeyAction(0)`, `:179`, `:698`).
    const TILDE_KEYS: [(&str, Action); 7] = [
        ("1", Action::Home),
        ("3", Action::Delete),
        ("4", Action::End),
        ("5", Action::PageUp),
        ("6", Action::PageDown),
        ("7", Action::Home),
        ("8", Action::End),
    ];

    #[test]
    fn a_modifier_field_of_1_is_the_bare_tilde_key() {
        // `const modifiers = if (param.* > 0) param.* - 1 else 0`
        // (`escape_parser.zig:696@481104fd`): `1` is one more than no
        // modifier at all, and with none the stage reads the bare key --
        // Delete through `forwardDeleteKeyAction(0)` (`:698`, `:179`), the
        // others through the switch below the moves (`:712-718`).
        for (key, want) in TILDE_KEYS {
            assert_eq!(
                tilde(key, Some("1")),
                vec![Input::Action(want)],
                "CSI {key} ; 1 ~"
            );
        }
    }

    #[test]
    fn an_empty_modifier_field_is_the_bare_tilde_key() {
        // The `;` hands the key's number on and starts the next field at
        // `0` (`escape_parser.zig:606-611@481104fd`); with no digit after it
        // the `~` reads `0`, no modifier (`:694-696`), and the bare key.
        for (key, want) in TILDE_KEYS {
            assert_eq!(
                tilde(key, Some("")),
                vec![Input::Action(want)],
                "CSI {key} ; ~"
            );
        }
    }

    #[test]
    fn a_modifier_field_of_0_is_the_bare_tilde_key() {
        // `if (param.* > 0) ... else 0` (`escape_parser.zig:696@481104fd`):
        // `0` is no modifier, as an empty field is.
        for (key, want) in TILDE_KEYS {
            for field in ["0", "00"] {
                assert_eq!(
                    tilde(key, Some(field)),
                    vec![Input::Action(want)],
                    "CSI {key} ; {field} ~"
                );
            }
        }
    }

    #[test]
    fn a_leading_zero_in_a_tilde_field_is_the_number() {
        // The key's first digit is its number (`escape_parser.zig:584
        // @481104fd`) and every digit after it is appended to the number
        // (`appendCsiDigitSaturating`,
        // `escape_parser.zig:19-23`; `:600-602` for the key, `:663-665` for
        // the modifier, `@481104fd`), so a zero in front changes nothing.
        for (key, want) in TILDE_KEYS {
            for spelling in [format!("0{key}"), format!("00{key}")] {
                assert_eq!(
                    tilde(&spelling, None),
                    vec![Input::Action(want)],
                    "CSI {spelling} ~"
                );
                assert_eq!(
                    tilde(&spelling, Some("1")),
                    vec![Input::Action(want)],
                    "CSI {spelling} ; 1 ~"
                );
            }
        }
        for (key, modifier, want) in [
            ("1", "05", Action::DraftStart { shifted: false }),
            ("8", "05", Action::DraftEnd { shifted: false }),
            ("3", "05", Action::DeleteWordRight),
            ("03", "03", Action::DeleteWordRight),
            ("3", "009", Action::KillToEnd),
            ("05", "05", Action::ComposerPageUp),
        ] {
            assert_eq!(
                tilde(key, Some(modifier)),
                vec![Input::Action(want)],
                "CSI {key} ; {modifier} ~"
            );
        }
        // The paste markers are the one exception, upstream's too: they are
        // three digits exactly (`digit_count == 3`, `:625-626`), so `0200`
        // is the number 200, which is no key (`:634`), and opens nothing.
        for spelling in ["0200", "0201", "00200"] {
            assert_eq!(
                tilde(spelling, None),
                vec![Input::Action(Action::Ignore)],
                "CSI {spelling} ~"
            );
        }
    }

    #[test]
    fn a_modifier_field_past_256_is_read_as_upstreams_sixteen_bits() {
        // The field is a `u16` that saturates (`escape_parser.zig:19-23
        // @481104fd`), and the tilde stage reads all of it: any bit is a
        // modifier to the moves (`modifiers != 0`, `:699-711`), Ctrl's among
        // them the draft's edge, and Delete reads the raw bits (`:698`,
        // `forwardDeleteKeyAction`, `:176-180`), so a bit past eight is a
        // modifier it has no case for -- nothing -- unless Super, Alt or Ctrl
        // is among them.
        for (key, modifier, want) in [
            // 256: the ninth bit alone, the line's start.
            ("1", "257", Action::LineStart { shifted: false }),
            // 299: the ninth bit, Super, Alt and Shift; no Ctrl.
            ("4", "300", Action::LineEnd { shifted: true }),
            // 65534: Ctrl among the rest, Shift not.
            ("7", "65535", Action::DraftStart { shifted: false }),
            ("8", "99999", Action::DraftEnd { shifted: false }),
            ("5", "257", Action::ComposerPageUp),
            ("6", "300", Action::ComposerPageDown),
            // 256 and 257 (Shift): nothing Delete reads.
            ("3", "257", Action::Ignore),
            ("3", "258", Action::Ignore),
            // 258: Alt and the ninth bit.
            ("3", "259", Action::DeleteWordRight),
            // 264: Super and the ninth bit.
            ("3", "265", Action::KillToEnd),
            // 65535 once it saturates, so 65534: Super among the rest.
            ("3", "65536", Action::KillToEnd),
            ("3", "99999", Action::KillToEnd),
        ] {
            assert_eq!(
                tilde(key, Some(modifier)),
                vec![Input::Action(want)],
                "CSI {key} ; {modifier} ~"
            );
        }
    }

    #[test]
    fn the_key_and_the_keycode_saturate_rather_than_wrap() {
        // Every field stops at 65535 rather than wrapping
        // (`appendCsiDigitSaturating`, `escape_parser.zig:19-23@481104fd`),
        // the key and a key report's keycode as much as the modifier
        // (`a_modifier_field_past_256_is_read_as_upstreams_sixteen_bits`).
        // Wrapped to sixteen bits, 65537 would be 1, Home; saturated it is
        // 65535, no key (`:628-635`).
        assert_eq!(
            decode(b"\x1b[65537~"),
            vec![Input::Action(Action::Ignore)],
            "CSI 65537 ~"
        );
        // Wrapped, 65635 would be 99, Ctrl-C under Ctrl; saturated it is
        // 65535, which no branch of the key report names (`:185-266`).
        assert_eq!(
            decode(b"\x1b[27;5;65635~"),
            vec![Input::Action(Action::Ignore)],
            "CSI 27 ; 5 ; 65635 ~"
        );
    }

    #[test]
    fn a_tilde_sequence_past_the_csi_bound_is_read_as_every_csi_is() {
        // Not upstream's: its accumulators read any number of leading zeros
        // (`escape_parser.zig:600-603@481104fd`), and this decoder keeps a
        // sequence's parameters up to `MOST_BYTES` only (`Decoder::in_csi`),
        // the same bound for every `CSI`, recorded in `docs/parity.md`.
        let delete = |zeros: usize| {
            let mut bytes = b"\x1b[".to_vec();
            bytes.extend(std::iter::repeat_n(b'0', zeros));
            bytes.extend(b"3~");
            decode(&bytes)
        };
        // Up to 31 parameter bytes, the number: Delete.
        assert_eq!(delete(30), vec![Input::Action(Action::Delete)]);
        // From 32, the sequence is discarded to its final byte: nothing.
        assert_eq!(delete(31), vec![Input::Action(Action::Ignore)]);
        assert_eq!(delete(61), vec![Input::Action(Action::Ignore)]);
        // `delete(n)` is `n + 1` parameter bytes, the `3` counted: 63 are
        // still discarded to the final, the last before the release.
        assert_eq!(delete(62), vec![Input::Action(Action::Ignore)]);
        // From 64 bytes before the final, the discard gives up at the 64th
        // (`Decoder::discarding`), and every byte after it is typed: at 64
        // exactly, the `3` is the 64th and only the `~` is left.
        assert_eq!(
            delete(63),
            vec![Input::Action(Action::Ignore), Input::Text('~')]
        );
        assert_eq!(
            delete(64),
            vec![
                Input::Action(Action::Ignore),
                Input::Text('3'),
                Input::Text('~')
            ]
        );
    }

    #[test]
    fn delete_with_a_lock_bit_alone_is_nothing_as_upstream_reads_it() {
        // fx hands the tilde stage's raw modifiers to `forwardDeleteKeyAction`
        // (`escape_parser.zig:694-698@481104fd`), which is `.delete_next`
        // with no bit at all and nothing for a bit it has no case for --
        // Caps Lock (64), Num Lock (128) or both (192) alone
        // (`escape_parser.zig:176-180@481104fd`). Flipped from xfx's old
        // reading, which took the lock bits out of Delete's mask and so read
        // these three as Delete.
        for field in ["65", "129", "193"] {
            assert_eq!(
                tilde("3", Some(field)),
                vec![Input::Action(Action::Ignore)],
                "CSI 3 ; {field} ~"
            );
        }
        // With a modifier beside the lock bit, both read the modifier: Alt-
        // or Ctrl-Delete is the word to the right, Super-Delete the rest of
        // the line, and Shift or Hyper beside one is still nothing.
        for (field, want) in [
            ("67", Action::DeleteWordRight),
            ("69", Action::DeleteWordRight),
            ("73", Action::KillToEnd),
            ("66", Action::Ignore),
            ("81", Action::Ignore),
        ] {
            assert_eq!(
                tilde("3", Some(field)),
                vec![Input::Action(want)],
                "CSI 3 ; {field} ~"
            );
        }
        // The moves count a lock bit as a modifier too (`modifiers != 0`,
        // `:699-711`), and a modifier with no Ctrl is the line's edge or the
        // page: here the line's start or end, and on `5` and `6` the
        // composer's page move, which the full transcript does not take
        // (`a_page_key_held_with_a_modifier_is_upstreams_composer_move_to_a_page`).
        for (key, want) in TILDE_KEYS {
            let want = match want {
                Action::Delete => continue,
                Action::PageUp => Action::ComposerPageUp,
                Action::PageDown => Action::ComposerPageDown,
                Action::Home => Action::LineStart { shifted: false },
                Action::End => Action::LineEnd { shifted: false },
                other => other,
            };
            for field in ["65", "129", "193"] {
                assert_eq!(
                    tilde(key, Some(field)),
                    vec![Input::Action(want)],
                    "CSI {key} ; {field} ~"
                );
            }
        }
    }

    #[test]
    fn a_third_tilde_field_is_a_key_report_whatever_the_first_holds() {
        // A second `;` hands the modifier on and starts the keycode
        // (`escape_parser.zig:668-674@481104fd`), and its `~` resolves
        // `kittyUnicodeKeyAction(keycode, modifiers)` (`:746-752`): the first
        // field is overwritten, so any number there is the same report, and
        // the other two are numbers as every tilde field is (`:741-744`;
        // `:749` for the modifier, `0` and `1` alike holding none).
        for (spelling, want) in [
            ("1;5;99", Action::Cancel),
            ("7;5;97", Action::Home),
            ("4;5;101", Action::End),
            ("3;;13", Action::Submit),
            ("200;5;99", Action::Cancel),
            ("027;5;99", Action::Cancel),
            ("27;0;13", Action::Submit),
            ("27;05;099", Action::Cancel),
            // 260 is Ctrl (4) once the lock and higher bits are masked off,
            // as `kittyUnicodeKeyAction` masks every report (`:186-187`).
            ("27;261;99", Action::Cancel),
        ] {
            assert_eq!(
                decode(format!("\x1b[{spelling}~").as_bytes()),
                vec![Input::Action(want)],
                "CSI {spelling} ~"
            );
        }
        // Still nothing: a keycode no key has (`1`, an empty field), a fourth
        // field (`:754`, a `;` is no digit), and an empty first field (a digit
        // starts the stage, `:583-589`).
        for spelling in ["7;5;1", "3;5;", "27;5;99;1", ";5;99", ";5"] {
            assert_eq!(
                decode(format!("\x1b[{spelling}~").as_bytes()),
                vec![Input::Action(Action::Ignore)],
                "CSI {spelling} ~"
            );
        }
    }

    #[test]
    fn super_a_c_and_x_are_the_composers_selection_keys() {
        // `escape_parser.zig` at `c1db919`, :223-231: Super with `a`, `c` or
        // `x` in either case, whatever else is held, in both report spellings.
        for (bytes, action) in [
            (&b"\x1b[97;9u"[..], Action::SelectAll),
            (b"\x1b[65;10u", Action::SelectAll),
            (b"\x1b[99;9u", Action::CopySelection),
            (b"\x1b[99;13u", Action::CopySelection),
            (b"\x1b[120;9u", Action::CutSelection),
            (b"\x1b[27;9;120~", Action::CutSelection),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(action)], "{bytes:?}");
        }
    }

    #[test]
    fn ctrl_o_and_the_page_keys_are_the_full_transcripts_in_every_spelling_upstream_reads() {
        // `escape_parser.zig` at `c1db919`: the control byte (:270), kitty's
        // Ctrl+O and only Ctrl+O (:111-114, :252), the tilde page keys
        // (:632-633) and the bare keypad ones (:169-173). One action per key
        // whatever the spelling, so the screen has one binding to answer.
        for (bytes, action) in [
            (&b"\x0f"[..], Action::ToggleTranscript),
            (b"\x1b[111;5u", Action::ToggleTranscript),
            (b"\x1b[79;5u", Action::ToggleTranscript),
            (b"\x1b[27;5;111~", Action::ToggleTranscript),
            (b"\x1b[5~", Action::PageUp),
            (b"\x1b[6~", Action::PageDown),
            (b"\x1b[57421u", Action::PageUp),
            (b"\x1b[57422u", Action::PageDown),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(action)], "{bytes:?}");
        }
        // The tilde page key in the spellings upstream reads as its number
        // with no modifier -- a leading zero, a modifier field of `1`
        // (`escape_parser.zig:600-602`, `:696`, `:715@481104fd`) -- is the
        // same page key.
        assert_eq!(csi(b"05", b'~'), Action::PageUp);
        assert_eq!(csi(b"5;1", b'~'), Action::PageUp);
    }

    #[test]
    fn a_page_key_held_with_a_modifier_is_upstreams_composer_move_to_a_page() {
        // The tilde page keys with any bit in the modifier field are
        // `composerMove(.page_up/.page_down, modifiers)`
        // (`escape_parser.zig:699`, `:708-709@481104fd`), every bit counted,
        // the lock bits and the bits past eight too; `0`, `1` and an empty
        // field are the bare key (`:696`, `:715-716`).
        for (key, up) in [("5", true), ("6", false), ("05", true)] {
            let (moved, bare) = if up {
                (Action::ComposerPageUp, Action::PageUp)
            } else {
                (Action::ComposerPageDown, Action::PageDown)
            };
            for (modifier, held, _, _) in TILDE_MODIFIERS {
                assert_eq!(
                    tilde(key, Some(modifier)),
                    vec![Input::Action(moved)],
                    "CSI {key} ; {modifier} ~ ({held})"
                );
            }
            for modifier in ["05", "129", "257", "65535", "99999"] {
                assert_eq!(
                    tilde(key, Some(modifier)),
                    vec![Input::Action(moved)],
                    "CSI {key} ; {modifier} ~"
                );
            }
            for modifier in [None, Some("1"), Some(""), Some("0"), Some("01")] {
                assert_eq!(
                    tilde(key, modifier),
                    vec![Input::Action(bare)],
                    "CSI {key} ; {modifier:?} ~"
                );
            }
        }
        // The keypad's page keys mask the lock bits first (`:186-187`), so
        // Caps Lock or Num Lock alone is the bare key; Shift, Alt, Ctrl or
        // Super is the composer move (`pageKeyAction`, `:169-173`, reached at
        // `:198-199`); Hyper or Meta among them is no keypad key at all, and
        // nothing else of the report names it (`:191`, `:265`).
        for (code, moved, bare) in [
            (57421, Action::ComposerPageUp, Action::PageUp),
            (57422, Action::ComposerPageDown, Action::PageDown),
        ] {
            for modifier in ["2", "3", "5", "9", "6", "16", "69", "137"] {
                assert_eq!(
                    decode(format!("\x1b[{code};{modifier}u").as_bytes()),
                    vec![Input::Action(moved)],
                    "CSI {code} ; {modifier} u"
                );
            }
            for spelling in ["", ";1", ";65", ";129", ";193"] {
                assert_eq!(
                    decode(format!("\x1b[{code}{spelling}u").as_bytes()),
                    vec![Input::Action(bare)],
                    "CSI {code} {spelling} u"
                );
            }
            for modifier in ["17", "33", "18", "21"] {
                assert_eq!(
                    decode(format!("\x1b[{code};{modifier}u").as_bytes()),
                    vec![Input::Action(Action::Ignore)],
                    "CSI {code} ; {modifier} u"
                );
            }
            // A repeat is the key, as a press is; a release is nothing.
            assert_eq!(
                decode(format!("\x1b[{code};5:2u").as_bytes()),
                vec![Input::Action(moved)],
            );
            assert_eq!(
                decode(format!("\x1b[{code};5:3u").as_bytes()),
                vec![Input::Action(Action::Ignore)],
            );
            // And the same report as a tilde's third field, whatever the
            // first holds (`:746-752`).
            for (spelling, want) in [
                (format!("27;5;{code}"), moved),
                (format!("1;3;{code}"), moved),
                (format!("27;1;{code}"), bare),
                (format!("27;65;{code}"), bare),
            ] {
                assert_eq!(
                    decode(format!("\x1b[{spelling}~").as_bytes()),
                    vec![Input::Action(want)],
                    "CSI {spelling} ~"
                );
            }
        }
    }

    #[test]
    fn alt_enter_in_its_legacy_spelling_inserts_a_newline_rather_than_submitting() {
        // `escape_parser.zig` at `c1db919`, :515-519: `ESC CR` and `ESC LF`
        // are Alt-Enter, and Alt-Enter is a newline -- the same key the `u`
        // spelling (`ESC[13;3u`) is. Replayed, it would be an Escape and then
        // a Submit: a prompt sent on a key that means "not yet", and two of
        // them inside the double-Esc window would clear the draft as well.
        assert_eq!(
            decode(b"\x1b\r"),
            vec![Input::Action(Action::InsertNewline)]
        );
        assert_eq!(
            decode(b"\x1b\n"),
            vec![Input::Action(Action::InsertNewline)]
        );
        assert_eq!(
            decode(b"\x1b\r\x1b\r"),
            vec![
                Input::Action(Action::InsertNewline),
                Input::Action(Action::InsertNewline)
            ],
            "two Alt-Enters armed the composer-clearing gesture"
        );
        // Alt-Backspace keeps its own carve-out.
        assert_eq!(
            decode(&[0x1b, 0x7f]),
            vec![Input::Action(Action::DeleteWordBackward)]
        );
    }

    #[test]
    fn a_captured_ctrl_letter_split_across_reads_decodes_once() {
        // The same one-byte-at-a-time discipline
        // `a_redo_sequence_split_across_reads_decodes_once` proves for the
        // two Super+Z spellings, proved here for the three captured
        // Ctrl-letter tilde chords -- `feed` is a byte at a time, which is
        // the shape a terminal really delivers a chord in.
        for (sequence, action) in [
            (&b"\x1b[27;5;99~"[..], Action::Cancel),
            (&b"\x1b[27;5;100~"[..], Action::Eof),
            (&b"\x1b[27;5;117~"[..], Action::KillToStart),
        ] {
            let mut decoder = Decoder::new();
            let now = Instant::now();
            let mut out = Vec::new();
            for byte in sequence {
                decoder.feed(*byte, now, &mut out);
            }
            assert_eq!(
                out,
                vec![Input::Action(action)],
                "{sequence:?} did not decode to one {action:?}"
            );
        }
    }

    #[test]
    fn a_pasted_captured_ctrl_letter_is_content_not_a_cancel() {
        // Paste is data, not keys (module doc, "Paste is data, not keys"):
        // the captured Ctrl-C spelling between the paste markers comes back
        // byte for byte as `PasteByte`, the same as `0x03` already does in
        // `a_paste_still_owns_every_byte_between_its_markers`, and not as
        // `Action::Cancel`.
        let out = decode(b"\x1b[200~\x1b[27;5;99~\x1b[201~");
        let pasted: Vec<u8> = out
            .iter()
            .filter_map(|event| match event {
                Input::PasteByte(byte) => Some(*byte),
                _ => None,
            })
            .collect();
        assert_eq!(
            pasted,
            b"\x1b[27;5;99~".to_vec(),
            "a captured Ctrl-C inside a paste was decoded instead of pasted"
        );
        assert!(
            !out.contains(&Input::Action(Action::Cancel)),
            "a pasted Ctrl-C cancelled something: {out:?}"
        );
    }

    #[test]
    fn a_redo_sequence_split_across_reads_decodes_once() {
        // `feed` takes one byte at a time, which is the shape a terminal really
        // delivers a chord in: a decoder that resolved on a read boundary would
        // read one keystroke as two.
        for sequence in [&b"\x1b[122;10u"[..], &b"\x1b[27;10;122~"[..]] {
            let mut decoder = Decoder::new();
            let now = Instant::now();
            let mut out = Vec::new();
            for byte in sequence {
                decoder.feed(*byte, now, &mut out);
            }
            assert_eq!(
                out,
                vec![Input::Action(Action::Redo)],
                "{sequence:?} did not decode to one redo"
            );
        }
    }

    #[test]
    fn shift_tab_is_one_key_in_all_three_spellings() {
        // `escape_parser.zig` at `c1db919`: `CSI Z` (:569), `CSI 1;<m> Z` with
        // a modifier (:723-725), and kitty's Tab with Shift (:254).
        for bytes in [
            &b"\x1b[Z"[..],
            b"\x1b[1;2Z",
            b"\x1b[1;6Z",
            b"\x1b[9;2u",
            b"\x1b[9;6u",
        ] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(Action::BackTab)],
                "{bytes:?}"
            );
        }
        // A modifier field that says "no modifier" is not a spelling upstream
        // has, and a parameter that is not a modifier is not Shift-Tab.
        for bytes in [&b"\x1b[1;1Z"[..], b"\x1b[2Z", b"\x1b[1;Z"] {
            assert_eq!(
                decode(bytes),
                vec![Input::Action(Action::Ignore)],
                "{bytes:?}"
            );
        }
        assert_eq!(decode(b"\x1b[9u"), vec![Input::Action(Action::Tab)]);
    }

    #[test]
    fn arrows_arrive_as_csi_and_as_ss3() {
        // escape_parser.zig:456-464, :535-553
        assert_eq!(decode(b"\x1b[A"), vec![Input::Action(Action::Up)]);
        assert_eq!(decode(b"\x1b[D"), vec![Input::Action(Action::Left)]);
        assert_eq!(decode(b"\x1bOC"), vec![Input::Action(Action::Right)]);
    }

    #[test]
    fn home_end_and_the_tilde_keys_are_decoded() {
        // escape_parser.zig:526-533
        assert_eq!(decode(b"\x1b[H"), vec![Input::Action(Action::Home)]);
        assert_eq!(decode(b"\x1b[F"), vec![Input::Action(Action::End)]);
        assert_eq!(decode(b"\x1b[1~"), vec![Input::Action(Action::Home)]);
        assert_eq!(decode(b"\x1b[3~"), vec![Input::Action(Action::Delete)]);
        assert_eq!(decode(b"\x1b[4~"), vec![Input::Action(Action::End)]);
    }

    #[test]
    fn a_modified_arrow_moves_by_word() {
        // escape_parser.zig:52-88; Phase 1 keeps the ctrl/alt word moves and
        // drops the selection bit, which has no selection to extend yet.
        assert_eq!(decode(b"\x1b[1;5C"), vec![Input::Action(Action::WordRight)]);
        assert_eq!(decode(b"\x1b[1;3D"), vec![Input::Action(Action::WordLeft)]);
    }

    #[test]
    fn bracketed_paste_markers_need_exactly_three_digits() {
        // escape_parser.zig:520-524
        assert_eq!(
            decode(b"\x1b[200~"),
            vec![Input::Action(Action::PasteStart)]
        );
        assert_eq!(decode(b"\x1b[201~"), vec![Input::Action(Action::PasteEnd)]);
        assert_eq!(decode(b"\x1b[20~"), vec![Input::Action(Action::Ignore)]);
    }

    #[test]
    fn the_paste_markers_are_matched_by_their_exact_spelling() {
        // A parameter that merely *parses* as 200 is not the marker. The end
        // marker is matched byte for byte inside a paste, so a start matched
        // loosely opens a paste that spelling can never close: the session
        // latches, and every keystroke after it becomes content.
        for opener in [
            &b"\x1b[0200~"[..],
            &b"\x1b[00200~"[..],
            &b"\x1b[200;1~"[..],
            &b"\x1b[2000~"[..],
            &b"\x1b[ 200~"[..],
        ] {
            let mut decoder = Decoder::new();
            let now = Instant::now();
            let mut out = Vec::new();
            for byte in opener {
                decoder.feed(*byte, now, &mut out);
            }
            assert_eq!(out, vec![Input::Action(Action::Ignore)], "{opener:?}");
            assert!(!decoder.pasting(), "a paste was opened by {opener:?}");
        }
        for closer in [&b"\x1b[0201~"[..], &b"\x1b[201;1~"[..], &b"\x1b[2010~"[..]] {
            assert_eq!(
                decode(closer),
                vec![Input::Action(Action::Ignore)],
                "{closer:?}"
            );
        }
        // The exact spellings, and the same strictness from inside a paste: a
        // variant end marker is content, and the real one still closes.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~\x1b[0201~\x1b[201~" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(
            deliver(&mut decoder, &mut out),
            Delivery::Pasted { dropped: 0 }
        );
        assert!(!decoder.pasting(), "the exact end marker did not close");
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, Input::PasteByte(_)))
                .count(),
            7,
            "the variant end marker was not content: {out:?}"
        );
        assert_eq!(
            out.first(),
            Some(&Input::Action(Action::PasteStart)),
            "{out:?}"
        );
        assert_eq!(
            out.last(),
            Some(&Input::Action(Action::PasteEnd)),
            "{out:?}"
        );
    }

    #[test]
    fn a_sequence_is_a_key_only_in_the_exact_shapes_a_terminal_sends_one() {
        // `CSI 999 C` is a cursor-forward *command*, not the Right arrow, and
        // `CSI 1;5;9 C` is a shape this session cannot name. Reading either as
        // movement is guessing, and the answer to input this decoder cannot
        // name is the same everywhere: `Ignore`.
        for stream in [
            &b"\x1b[999C"[..],
            &b"\x1b[1;5;9C"[..],
            &b"\x1b[2;5C"[..],
            &b"\x1b[;5C"[..],
            &b"\x1b[1;C"[..],
            &b"\x1b[1;5:3C"[..],
            &b"\x1b[1;257C"[..],
            // The tilde keys read upstream's numbers instead
            // (`a_leading_zero_in_a_tilde_field_is_the_number` and the tests
            // beside it), and these are no key there either: a third field
            // whose keycode no key has, a code no key has (Insert's `2`
            // among them), a parameter that is no digit, and no field at
            // all (`escape_parser.zig:583-589`, `:620`, `:634`, `:746-754`;
            // a colon moves the report to the event-type stage, `:676-684`,
            // whose `~` is discarded, `:779`, `:349-351@481104fd`).
            &b"\x1b[7;5;1~"[..],
            &b"\x1b[3;5;1~"[..],
            &b"\x1b[30~"[..],
            &b"\x1b[2~"[..],
            &b"\x1b[1;5:1~"[..],
            &b"\x1b[?1~"[..],
            &b"\x1b[ 1~"[..],
            &b"\x1b[~"[..],
        ] {
            assert_eq!(
                decode(stream),
                vec![Input::Action(Action::Ignore)],
                "{stream:?}"
            );
        }
        // The two shapes that are keys, including the shift modifier -- on
        // Left and Right the composer move an approval's choice leaves alone;
        // on Up and Down the selection move a question's field binds.
        assert_eq!(decode(b"\x1b[C"), vec![Input::Action(Action::Right)]);
        assert_eq!(
            decode(b"\x1b[1;2C"),
            vec![Input::Action(Action::ComposerRight)]
        );
        assert_eq!(decode(b"\x1b[1;2A"), vec![Input::Action(Action::SelectUp)]);
        assert_eq!(
            decode(b"\x1b[1;2B"),
            vec![Input::Action(Action::SelectDown)]
        );
        assert_eq!(decode(b"\x1b[1;6A"), vec![Input::Action(Action::SelectUp)]);
        assert_eq!(
            decode(b"\x1b[1;5A"),
            vec![Input::Action(Action::ComposerUp)]
        );
        assert_eq!(decode(b"\x1b[1;5C"), vec![Input::Action(Action::WordRight)]);
        // Super with every other modifier: Super's arm, the line's start.
        assert_eq!(
            decode(b"\x1b[1;16D"),
            vec![Input::Action(Action::LineStart { shifted: true })]
        );
        assert_eq!(
            decode(b"\x1b[1;5H"),
            vec![Input::Action(Action::DraftStart { shifted: false })]
        );
        assert_eq!(decode(b"\x1b[1~"), vec![Input::Action(Action::Home)]);
        assert_eq!(decode(b"\x1b[3~"), vec![Input::Action(Action::Delete)]);
        assert_eq!(decode(b"\x1b[4~"), vec![Input::Action(Action::End)]);
    }

    #[test]
    fn every_modifier_on_the_vertical_arrows_is_kept_apart_from_the_arrow() {
        // `modifiedArrowAction` (`escape_parser.zig:73-108@481104fd`): Super
        // first (`draft_start`/`draft_end`), then Alt (`paragraph_up`/`_down`),
        // then Ctrl (`visual_up`/`_down`), then Shift (the same, extending a
        // selection); a mask with none of the four is the plain arrow
        // (`:727-733`). The CSI modifier is one more than the mask (`:722`),
        // kitty's arrow codes (`:38-39`) and keypad arrows (`:196-197`) take the
        // same table (`:163-167`, `:208-214`). This decoder's own
        // classification (`cursor`): Super is `DraftStart`/`DraftEnd` with
        // Shift remembered, Alt without Super `ParagraphUp`/`ParagraphDown`
        // (fx's paragraph move, Shift or Ctrl or not), Shift with neither
        // `SelectUp`/`SelectDown` (fx's `visual_up` extending a selection,
        // the one move a question's choice binds, `src/ui/input/runtime.zig:184-189`),
        // and Ctrl alone `ComposerUp`/`ComposerDown`.
        let start = |shifted| Action::DraftStart { shifted };
        let end = |shifted| Action::DraftEnd { shifted };
        for (bytes, expected) in [
            // The twelve of `p5-approval-vertical-keys`.
            (&b"\x1b[1;2B"[..], Action::SelectDown),
            (b"\x1b[1;5B", Action::ComposerDown),
            (b"\x1b[1;9B", end(false)),
            (b"\x1b[1;3B", Action::ParagraphDown),
            (b"\x1b[57353;3u", Action::ParagraphDown),
            (&[0x0e], Action::HistoryNext),
            (b"\x1b[1;2A", Action::SelectUp),
            (b"\x1b[1;5A", Action::ComposerUp),
            (b"\x1b[1;9A", start(false)),
            (b"\x1b[1;3A", Action::ParagraphUp),
            (b"\x1b[57352;3u", Action::ParagraphUp),
            (&[0x10], Action::ControlP),
            // Two modifiers at once: Super wins over all, then Alt over Ctrl
            // and Shift (`escape_parser.zig:83`), then Shift over Ctrl --
            // Ctrl-Shift-Up is fx's `visual_up` extending a selection
            // (`escape_parser.zig:90-94`), a question's choice move, and
            // Shift-Alt-Up its `paragraph_up`, which no choice takes.
            (b"\x1b[1;10A", start(true)),
            (b"\x1b[1;15B", end(false)),
            (b"\x1b[1;16B", end(true)),
            (b"\x1b[1;6A", Action::SelectUp),
            (b"\x1b[1;4B", Action::ParagraphDown),
            (b"\x1b[1;4A", Action::ParagraphUp),
            (b"\x1b[1;8A", Action::ParagraphUp),
            (b"\x1b[57419;4u", Action::ParagraphUp),
            (b"\x1b[57353;8u", Action::ParagraphDown),
            (b"\x1b[1;7A", Action::ParagraphUp),
            (b"\x1b[1;6B", Action::SelectDown),
            (b"\x1b[1;8B", Action::ParagraphDown),
            // Super with two more held, masks 11-14 (`CSI 1;12` to `1;15`):
            // Super's arm, Shift remembered.
            (b"\x1b[1;12A", start(true)),
            (b"\x1b[1;12B", end(true)),
            (b"\x1b[1;13A", start(false)),
            (b"\x1b[1;13B", end(false)),
            (b"\x1b[1;14A", start(true)),
            (b"\x1b[1;14B", end(true)),
            (b"\x1b[1;15A", start(false)),
            // The kitty arrows and keypad arrows, through the same table.
            (b"\x1b[57352;9u", start(false)),
            (b"\x1b[57353;10u", end(true)),
            (b"\x1b[57352;2u", Action::SelectUp),
            (b"\x1b[57419;5u", Action::ComposerUp),
            // Ctrl with Alt is Alt's (`escape_parser.zig:83` before :90).
            (b"\x1b[1;7B", Action::ParagraphDown),
            (b"\x1b[57420;7u", Action::ParagraphDown),
            (b"\x1b[57420;9u", end(false)),
            (b"\x1b[57420;3u", Action::ParagraphDown),
            // No modifier the table reads: the arrow.
            (b"\x1b[A", Action::Up),
            (b"\x1b[1;1B", Action::Down),
            (b"\x1bOB", Action::Down),
            (b"\x1b[57352u", Action::Up),
            (b"\x1b[57420u", Action::Down),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(expected)], "{bytes:?}");
        }
    }

    #[test]
    fn every_modifier_on_left_right_home_and_end_is_upstreams_move() {
        // The rest of `modifiedArrowAction` (`escape_parser.zig:73-108
        // @481104fd`), in its order. Super first, whatever else is held: Left
        // and Right `line_start`/`line_end`, Home and End
        // `draft_start`/`draft_end` (`:74-82`). Then Alt: Left and Right by
        // word (`:86-87`), and no Home or End -- the arm answers `null` and
        // the plain key follows (`:88`, `:166`, `:727-733`), Ctrl or Shift
        // held too. Then Ctrl: by word, and Home and End the draft's edges
        // (`:91-96`). Then Shift: the step, and Home and End the line's edges
        // (`:102-105`). Shift is remembered in each move's `shifted`
        // (`composerMove`, `:66-71`). The keypad's Left, Right, Home and End
        // take the same table (`navigationKeyAction`, `:163-167`, `:196-197`).
        let line_start = |shifted| Action::LineStart { shifted };
        let line_end = |shifted| Action::LineEnd { shifted };
        let start = |shifted| Action::DraftStart { shifted };
        let end = |shifted| Action::DraftEnd { shifted };
        for (bytes, expected) in [
            // Super on Left and Right, alone and with each other modifier
            // (masks 8-15, `CSI 1;9` to `1;16`).
            (&b"\x1b[1;9D"[..], line_start(false)),
            (b"\x1b[1;10D", line_start(true)),
            (b"\x1b[1;11D", line_start(false)),
            (b"\x1b[1;12D", line_start(true)),
            (b"\x1b[1;13D", line_start(false)),
            (b"\x1b[1;14D", line_start(true)),
            (b"\x1b[1;15D", line_start(false)),
            (b"\x1b[1;16D", line_start(true)),
            (b"\x1b[1;9C", line_end(false)),
            (b"\x1b[1;11C", line_end(false)),
            (b"\x1b[1;13C", line_end(false)),
            (b"\x1b[1;16C", line_end(true)),
            (b"\x1b[57417;13u", line_start(false)),
            (b"\x1b[57418;10u", line_end(true)),
            // Without Super: Alt or Ctrl by word, Shift the step.
            (b"\x1b[1;3D", Action::WordLeft),
            (b"\x1b[1;5D", Action::WordLeft),
            (b"\x1b[1;8C", Action::WordRight),
            (b"\x1b[1;2D", Action::ComposerLeft),
            (b"\x1b[1;2C", Action::ComposerRight),
            (b"\x1b[D", Action::Left),
            // Super on Home and End: the draft's edges.
            (b"\x1b[1;9H", start(false)),
            (b"\x1b[1;10H", start(true)),
            (b"\x1b[1;11H", start(false)),
            (b"\x1b[1;13H", start(false)),
            (b"\x1b[1;16H", start(true)),
            (b"\x1b[1;9F", end(false)),
            (b"\x1b[1;15F", end(false)),
            (b"\x1b[1;16F", end(true)),
            (b"\x1b[57423;9u", start(false)),
            (b"\x1b[57424;10u", end(true)),
            // Alt, with Ctrl or Shift or both and no Super: the plain key.
            (b"\x1b[1;3H", Action::Home),
            (b"\x1b[1;4H", Action::Home),
            (b"\x1b[1;7H", Action::Home),
            (b"\x1b[1;8H", Action::Home),
            (b"\x1b[1;3F", Action::End),
            (b"\x1b[1;7F", Action::End),
            (b"\x1b[57423;7u", Action::Home),
            (b"\x1b[57424;3u", Action::End),
            // Ctrl, with Shift or without: the draft's edges.
            (b"\x1b[1;5H", start(false)),
            (b"\x1b[1;6H", start(true)),
            (b"\x1b[1;5F", end(false)),
            (b"\x1b[1;6F", end(true)),
            (b"\x1b[57423;5u", start(false)),
            (b"\x1b[57424;6u", end(true)),
            // Shift alone: the line's edges.
            (b"\x1b[1;2H", line_start(true)),
            (b"\x1b[1;2F", line_end(true)),
            (b"\x1b[57423;2u", line_start(true)),
            (b"\x1b[57424;2u", line_end(true)),
            // Nothing the table reads: the key.
            (b"\x1b[H", Action::Home),
            (b"\x1b[F", Action::End),
            (b"\x1b[1;1H", Action::Home),
            (b"\x1bOH", Action::Home),
            (b"\x1b[57423u", Action::Home),
            (b"\x1b[57424u", Action::End),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(expected)], "{bytes:?}");
        }

        // And every mask, generated: fx's tables transcribed once, arm by arm
        // and in their order, then mapped to the action xfx spells each
        // result with. The rows above are the same table's named cases, a
        // check on this transcription as much as on the decoder. Every mask
        // a modifier field holds (`1` to `256`), each with and without the
        // meta prefix: a second `ESC` in front of the sequence, which fx
        // keeps as a bit of the stage (`escape_parser.zig:25`, `:552-555`)
        // and its CSI and SS3 stages carry (`setBaseEscapeStage`, `:291-293`).
        #[derive(Clone, Copy)]
        enum Move {
            LineStart,
            LineEnd,
            DraftStart,
            DraftEnd,
            ParagraphUp,
            ParagraphDown,
            WordLeft,
            WordRight,
            VisualUp,
            VisualDown,
            CharacterLeft,
            CharacterRight,
        }
        // What fx resolves a key to: its plain key (`plainNavigationAction`,
        // `:149-159`), a composer move with its Shift, or `.ignore`.
        #[derive(Clone, Copy)]
        enum Fx {
            Plain,
            Moved(Move, bool),
            Ignore,
        }
        const SHIFT_BIT: u16 = 0x01;
        const ALT_BIT: u16 = 0x02;
        const CTRL_BIT: u16 = 0x04;
        const SUPER_BIT: u16 = 0x08;
        // `modifiedArrowAction` (`escape_parser.zig:73-108@481104fd`): `None`
        // is its `null`. Only the four bits are read, so Hyper (16), Meta's
        // bit (32) and the lock bits (64, 128) change nothing, and
        // `meta_prefixed` is read once, beside Alt's bit (`:83`).
        fn modified_arrow_action(byte: u8, modifiers: u16, meta: bool) -> Option<(Move, bool)> {
            let shift = modifiers & SHIFT_BIT != 0;
            let held = |kind: Move| Some((kind, shift));
            if modifiers & SUPER_BIT != 0 {
                return match byte {
                    b'A' => held(Move::DraftStart),
                    b'B' => held(Move::DraftEnd),
                    b'C' => held(Move::LineEnd),
                    b'D' => held(Move::LineStart),
                    b'H' => held(Move::DraftStart),
                    b'F' => held(Move::DraftEnd),
                    _ => None,
                };
            }
            if meta || modifiers & ALT_BIT != 0 {
                return match byte {
                    b'A' => held(Move::ParagraphUp),
                    b'B' => held(Move::ParagraphDown),
                    b'C' => held(Move::WordRight),
                    b'D' => held(Move::WordLeft),
                    _ => None,
                };
            }
            if modifiers & CTRL_BIT != 0 {
                return match byte {
                    b'C' => held(Move::WordRight),
                    b'D' => held(Move::WordLeft),
                    b'A' => held(Move::VisualUp),
                    b'B' => held(Move::VisualDown),
                    b'H' => held(Move::DraftStart),
                    b'F' => held(Move::DraftEnd),
                    _ => None,
                };
            }
            if modifiers & SHIFT_BIT != 0 {
                return match byte {
                    b'A' => held(Move::VisualUp),
                    b'B' => held(Move::VisualDown),
                    b'C' => held(Move::CharacterRight),
                    b'D' => held(Move::CharacterLeft),
                    b'H' => held(Move::LineStart),
                    b'F' => held(Move::LineEnd),
                    _ => None,
                };
            }
            None
        }
        fn or_plain(upstream: Option<(Move, bool)>) -> Fx {
            upstream.map_or(Fx::Plain, |(kind, shifted)| Fx::Moved(kind, shifted))
        }
        // A cursor key's final byte. Bare (`ESC [ X`, `:561-568`) and in SS3
        // (`ESC O X`, `:637-644`): Up, Down, Left and Right the table's with
        // no modifier under the prefix, and the plain key without it; Home
        // and End the plain key either way. Held (`ESC [ 1 ; m X`,
        // `:721-737`): the table's, the plain key where it answers `null`.
        // The modifiers are one less than the field (`:722`).
        fn cursor_key(letter: u8, modifiers: u16, meta: bool) -> Fx {
            or_plain(modified_arrow_action(letter, modifiers, meta))
        }
        // A kitty report of a keypad key or of kitty's own Up and Down
        // (`kittyUnicodeKeyAction`, `:185-217`): the lock bits masked off
        // (`:187`); a keypad key with Hyper or Meta's bit is not the keypad,
        // and nothing after it reads a keypad code (`:191`, `:265`); a
        // keypad key otherwise `navigationKeyAction` (`:163-167`, `:196-197`);
        // kitty's Up and Down the table's, or `.ignore` where it answers
        // `null`, held or prefixed, and the plain key with neither
        // (`:208-217`).
        fn kitty_navigation(letter: u8, arrow: bool, modifiers: u16, meta: bool) -> Fx {
            let mods = modifiers & 0x3f;
            if !arrow {
                if mods & !(SHIFT_BIT | ALT_BIT | CTRL_BIT | SUPER_BIT) != 0 {
                    return Fx::Ignore;
                }
                if !meta && mods == 0 {
                    return Fx::Plain;
                }
                return or_plain(modified_arrow_action(letter, mods, meta));
            }
            if meta || mods != 0 {
                return modified_arrow_action(letter, mods, meta)
                    .map_or(Fx::Ignore, |(kind, shifted)| Fx::Moved(kind, shifted));
            }
            Fx::Plain
        }
        // The tilde Home and End with a modifier field (`:694-718`): the
        // bare key with none, else the draft's edge under Ctrl and the line's
        // otherwise, Shift extending. Neither tilde stage reads the prefix
        // (`:620-635`, `:694-719`).
        fn tilde_home_end(home: bool, modifiers: u16) -> Fx {
            if modifiers == 0 {
                return Fx::Plain;
            }
            let draft = modifiers & CTRL_BIT != 0;
            let kind = match (home, draft) {
                (true, true) => Move::DraftStart,
                (true, false) => Move::LineStart,
                (false, true) => Move::DraftEnd,
                (false, false) => Move::LineEnd,
            };
            Fx::Moved(kind, modifiers & SHIFT_BIT != 0)
        }
        // What xfx spells each result with. The selection Shift extends is
        // dropped where xfx has no action to remember it in
        // (COMPOSER-SELECTION-EXTEND): the word moves and the step.
        fn spelled(letter: u8, upstream: Fx) -> Action {
            let (kind, shifted) = match upstream {
                Fx::Ignore => return Action::Ignore,
                Fx::Plain => {
                    return match letter {
                        b'A' => Action::Up,
                        b'B' => Action::Down,
                        b'C' => Action::Right,
                        b'D' => Action::Left,
                        b'H' => Action::Home,
                        _ => Action::End,
                    };
                }
                Fx::Moved(kind, shifted) => (kind, shifted),
            };
            match kind {
                Move::LineStart => Action::LineStart { shifted },
                Move::LineEnd => Action::LineEnd { shifted },
                Move::DraftStart => Action::DraftStart { shifted },
                Move::DraftEnd => Action::DraftEnd { shifted },
                Move::ParagraphUp => Action::ParagraphUp,
                Move::ParagraphDown => Action::ParagraphDown,
                Move::WordLeft => Action::WordLeft,
                Move::WordRight => Action::WordRight,
                Move::VisualUp if shifted => Action::SelectUp,
                Move::VisualDown if shifted => Action::SelectDown,
                Move::VisualUp => Action::ComposerUp,
                Move::VisualDown => Action::ComposerDown,
                Move::CharacterLeft => Action::ComposerLeft,
                Move::CharacterRight => Action::ComposerRight,
            }
        }
        // One key, one action, and no `Escape` in front of it: the prefix is
        // part of the key, not a key of its own.
        let check = |bytes: String, want: Action| {
            assert_eq!(
                decode(bytes.as_bytes()),
                vec![Input::Action(want)],
                "{bytes:?}"
            );
        };
        let mut checked = 0;
        for meta in [false, true] {
            let prefix = if meta { "\x1b" } else { "" };
            for letter in *b"ABCDHF" {
                let key = char::from(letter);
                // The keypad's code for the letter, and kitty's own arrow
                // codes for Up and Down (`:134-144`, `:208-217`).
                let keypad: u32 = match letter {
                    b'A' => 57419,
                    b'B' => 57420,
                    b'C' => 57418,
                    b'D' => 57417,
                    b'H' => 57423,
                    _ => 57424,
                };
                let bare = spelled(letter, cursor_key(letter, 0, meta));
                check(format!("{prefix}\x1b[{key}"), bare);
                check(format!("{prefix}\x1bO{key}"), bare);
                checked += 2;
                for modifiers in 0..256u16 {
                    let field = modifiers + 1;
                    let want = spelled(letter, cursor_key(letter, modifiers, meta));
                    check(format!("{prefix}\x1b[1;{field}{key}"), want);
                    let want = spelled(letter, kitty_navigation(letter, false, modifiers, meta));
                    check(format!("{prefix}\x1b[{keypad};{field}u"), want);
                    checked += 2;
                    if matches!(letter, b'A' | b'B') {
                        let code = if letter == b'A' { KITTY_UP } else { KITTY_DOWN };
                        let want = spelled(letter, kitty_navigation(letter, true, modifiers, meta));
                        check(format!("{prefix}\x1b[{code};{field}u"), want);
                        checked += 1;
                    }
                    if matches!(letter, b'H' | b'F') {
                        let home = letter == b'H';
                        let want = spelled(letter, tilde_home_end(home, modifiers));
                        let keys: [&str; 2] = if home { ["1", "7"] } else { ["4", "8"] };
                        for tilde in keys {
                            check(format!("{prefix}\x1b[{tilde};{field}~"), want);
                            checked += 1;
                        }
                    }
                }
            }
        }
        // Each form with the prefix and without it: 6 letters bare and in
        // SS3, and with each of 256 masks in the CSI and keypad forms,
        // kitty's Up and Down, and four tilde keys.
        assert_eq!(checked, 2 * (6 * 2 + 256 * (6 * 2 + 2 + 4)));
        // And a field past 256 is no key here, where fx reads its low byte
        // (`appendCsiDigitSaturating`, `:19-23`; `:722`): the grammar's one
        // spelling per field, which kitty's field keeps too (`key_modifiers`),
        // recorded in `docs/parity.md`. The tilde keys read upstream's
        // numbers (`a_modifier_field_past_256_is_read_as_upstreams_sixteen_bits`).
        for stream in [&b"\x1b[1;257C"[..], b"\x1b[1;300H", b"\x1b\x1b[1;257A"] {
            assert_eq!(
                decode(stream),
                vec![Input::Action(Action::Ignore)],
                "{stream:?}"
            );
        }
    }

    #[test]
    fn two_escapes_a_person_pressed_are_two_and_so_are_two_in_one_burst() {
        // fx's rule for a second `ESC`: in front of anything it is the meta
        // prefix, a bit of the stage with no event (`escape_parser.zig:552-555`;
        // the clock started at it, `terminal_action_decoder.zig:42-44`,
        // `:186-192@481104fd`). With nothing behind it, fx delivers the pair as two
        // Escapes: its theme monitor, started at every launch
        // (`app_bootstrap_runtime.zig:481-483`), holds the first ESC and hands
        // the second to the key decoder at once (`theme_monitor.zig:82-93`),
        // which resolves it as one Escape (`escape_parser.zig:327-329`,
        // `terminal_action_decoder.zig:174-183`), and the held one follows on
        // its own after 75 ms (`theme_monitor.zig:7`, `:150-164`). fx's
        // captures show it: `p5-cancel-double-escape`'s burst clears a draft
        // and `-turn`'s cancels a turn. There is no rule per read.
        //
        // First the person: each Escape on its own, the quiet between them --
        // two Escapes, the gesture's two presses (`super::gesture`).
        let mut decoder = Decoder::new();
        let start = Instant::now();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        decoder.flush(start + Decoder::ESC_TIMEOUT, &mut out);
        let later = start + Decoder::ESC_TIMEOUT * 3;
        decoder.feed(0x1b, later, &mut out);
        decoder.flush(later + Decoder::ESC_TIMEOUT, &mut out);
        assert_eq!(
            out,
            vec![Input::Action(Action::Escape), Input::Action(Action::Escape)],
            "a person's two Escapes were not two"
        );
        // The same with no flush between them: the second byte, a quiet
        // later, finds the first already the Escape key (`feed`'s flush).
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(0x1b, start + Decoder::ESC_TIMEOUT, &mut out);
        decoder.flush(start + Decoder::ESC_TIMEOUT * 2, &mut out);
        assert_eq!(
            out,
            vec![Input::Action(Action::Escape), Input::Action(Action::Escape)],
            "an Escape that had gone quiet was read as the next one's prefix"
        );
        // Two in one burst are two Escapes, and so are three, as fx's
        // decoder resolves every ESC behind the monitor's held one as one:
        // nothing comes out until the quiet after the last.
        for burst in [&b"\x1b\x1b"[..], b"\x1b\x1b\x1b"] {
            let mut decoder = Decoder::new();
            let mut out = Vec::new();
            for byte in burst {
                decoder.feed(*byte, start, &mut out);
            }
            assert!(
                out.is_empty(),
                "{burst:?} resolved before the quiet: {out:?}"
            );
            decoder.flush(start + Decoder::ESC_TIMEOUT, &mut out);
            assert_eq!(
                out,
                vec![Input::Action(Action::Escape), Input::Action(Action::Escape)],
                "{burst:?} was not two Escapes"
            );
        }
        // The clock starts again at the second `ESC`: a flush a timeout after
        // the first and not after the second resolves nothing.
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        let second = start + Decoder::ESC_TIMEOUT / 2;
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(0x1b, second, &mut out);
        decoder.flush(start + Decoder::ESC_TIMEOUT, &mut out);
        assert!(
            out.is_empty(),
            "the prefix's clock ran from the first ESC: {out:?}"
        );
        decoder.flush(second + Decoder::ESC_TIMEOUT, &mut out);
        assert_eq!(
            out,
            vec![Input::Action(Action::Escape), Input::Action(Action::Escape)]
        );
        // And a prefix that went quiet is the Escape key whatever follows:
        // the byte after it is its own (`an_escape_that_went_quiet_...`).
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(b'[', start + Decoder::ESC_TIMEOUT, &mut out);
        assert_eq!(
            out,
            vec![
                Input::Action(Action::Escape),
                Input::Action(Action::Escape),
                Input::Text('[')
            ],
            "a quiet prefix swallowed the keystroke after it"
        );
    }

    #[test]
    fn a_prefixed_key_is_one_key_as_upstream_reads_it() {
        // The brief's three and their kin, each one key and no `Escape`: the
        // prefix is read where Alt's bit is (`escape_parser.zig:83@481104fd`),
        // so a prefixed Up is a paragraph, a prefixed Ctrl-Home the plain
        // Home (Alt's arm has no Home row, `:83-89`, `:727-733`), and Super
        // still wins (`:74-82`). A modifier field past 16 is read for its four
        // bits (`:73-108`, `:722`): Meta's bit (32) alone is the key, and
        // Ctrl with Caps Lock (`1;69`) the draft's start.
        for (bytes, expected) in [
            (&b"\x1b\x1b[A"[..], Action::ParagraphUp),
            (b"\x1b\x1b[B", Action::ParagraphDown),
            (b"\x1b\x1b[C", Action::WordRight),
            (b"\x1b\x1b[D", Action::WordLeft),
            (b"\x1b\x1bOA", Action::ParagraphUp),
            (b"\x1b\x1bOD", Action::WordLeft),
            (b"\x1b\x1b[H", Action::Home),
            (b"\x1b\x1bOF", Action::End),
            (b"\x1b\x1b[1;5H", Action::Home),
            (b"\x1b\x1b[1;9D", Action::LineStart { shifted: false }),
            (b"\x1b\x1b[1;2D", Action::WordLeft),
            (b"\x1b\x1b[1;5A", Action::ParagraphUp),
            (b"\x1b\x1b\x1b[A", Action::ParagraphUp),
            (b"\x1b[1;33H", Action::Home),
            (b"\x1b[1;69H", Action::DraftStart { shifted: false }),
            (b"\x1b[1;17C", Action::Right),
            (b"\x1b[1;129D", Action::Left),
            (b"\x1b[1;37C", Action::WordRight),
            (b"\x1b[1;256A", Action::DraftStart { shifted: true }),
            // Shift-Tab with any modifier at all (`:723-725`), the prefix
            // read by neither of its stages (`:569`).
            (b"\x1b[1;17Z", Action::BackTab),
            (b"\x1b[1;256Z", Action::BackTab),
            (b"\x1b\x1b[Z", Action::BackTab),
            (b"\x1b\x1b[1;2Z", Action::BackTab),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(expected)], "{bytes:?}");
        }
    }

    #[test]
    fn what_follows_a_prefix_is_read_as_upstreams_prefixed_stage_reads_it() {
        // The bytes the bare stage reads (`escape_parser.zig:501-560
        // @481104fd`) read the same behind the prefix: Alt-b, Alt-f, Alt-d,
        // Alt-Backspace and Alt-Enter. Anything else is `.ignore` and the
        // byte goes with it -- a control too: the replay is only for a bare
        // ESC (`prior_stage == 1`, `terminal_action_decoder.zig:92-101`), and
        // the prefixed stage is `0x81`.
        for (bytes, expected) in [
            (&b"\x1b\x1bb"[..], Action::AltB),
            (b"\x1b\x1bf", Action::AltF),
            (b"\x1b\x1bd", Action::DeleteWordRight),
            (b"\x1b\x1b\x7f", Action::DeleteWordBackward),
            (b"\x1b\x1b\x08", Action::DeleteWordBackward),
            (b"\x1b\x1b\r", Action::InsertNewline),
            (b"\x1b\x1b\n", Action::InsertNewline),
            (b"\x1b\x1bx", Action::Ignore),
            (b"\x1b\x1bo", Action::Ignore),
            (b"\x1b\x1b\x03", Action::Ignore),
            (b"\x1b\x1b\x02", Action::Ignore),
            (b"\x1b\x1b\x09", Action::Ignore),
            // The tilde stages read no prefix (`escape_parser.zig:620-635`,
            // `:694-719`).
            (b"\x1b\x1b[1~", Action::Home),
            (b"\x1b\x1b[5~", Action::PageUp),
            (b"\x1b\x1b[6;5~", Action::ComposerPageDown),
            (b"\x1b\x1b[3~", Action::Delete),
            (b"\x1b\x1b[3;5~", Action::DeleteWordRight),
            (b"\x1b\x1b[7;5~", Action::DraftStart { shifted: false }),
            // A key report reads it where `kittyUnicodeKeyAction` does
            // (`escape_parser.zig:185-266`): Escape is Escape (`:188`); a keypad digit is not
            // typed (`:195`) and nothing after reads its code (`:265`); the
            // keypad's Enter is Enter's (`:203`), and Enter with Ctrl Enter
            // still, through the bare Enter (`:218`, `:262`); Shift-Space is
            // not a space (`:222`); `d` deletes the word on its right with
            // anything held (`:251`), before Ctrl could make it `0x04`; `o`
            // is nothing (`:111-114`); `b` with nothing held is no Alt-b
            // (`:243`); the keypad's page keys and Delete read no prefix
            // (`:169-180`, `:198-205`).
            (b"\x1b\x1b[27u", Action::Escape),
            (b"\x1b\x1b[57399u", Action::Ignore),
            (b"\x1b\x1b[57399;2u", Action::Ignore),
            (b"\x1b\x1b[57414u", Action::Submit),
            (b"\x1b\x1b[13;5u", Action::Submit),
            (b"\x1b\x1b[13;2u", Action::InsertNewline),
            (b"\x1b\x1b[32;2u", Action::Ignore),
            (b"\x1b\x1b[100u", Action::DeleteWordRight),
            (b"\x1b\x1b[100;5u", Action::DeleteWordRight),
            (b"\x1b\x1b[27;5;100~", Action::DeleteWordRight),
            (b"\x1b\x1b[111;5u", Action::Ignore),
            (b"\x1b\x1b[27;5;111~", Action::Ignore),
            (b"\x1b\x1b[98u", Action::Ignore),
            (b"\x1b\x1b[98;3u", Action::AltB),
            (b"\x1b\x1b[57421u", Action::PageUp),
            (b"\x1b\x1b[57426u", Action::Delete),
            (b"\x1b\x1b[97;9u", Action::SelectAll),
            (b"\x1b\x1b[99;5u", Action::Cancel),
            // kitty's Up and Down with Hyper alone: `.ignore` bare
            // (`:208-217`), a paragraph under the prefix (`:209`, `:83`).
            (b"\x1b[57352;17u", Action::Ignore),
            (b"\x1b\x1b[57352;17u", Action::ParagraphUp),
            (b"\x1b\x1b[57353;33u", Action::ParagraphDown),
            // A release is never a key, prefixed or not
            // (`escape_parser.zig:774-777`).
            (b"\x1b\x1b[100;1:3u", Action::Ignore),
            // An unknown sequence is one `.ignore`, the prefix with it
            // (`escape_parser.zig:589`, `:349-351`).
            (b"\x1b\x1b[>4;2m", Action::Ignore),
            (b"\x1b\x1b[999C", Action::Ignore),
        ] {
            assert_eq!(decode(bytes), vec![Input::Action(expected)], "{bytes:?}");
        }
        // Shift+Space under the prefix, and a keypad digit: nothing typed.
        assert_eq!(typed(b"\x1b\x1b[32;2u\x1b\x1b[57400u"), "");
        // A paste's start marker behind the prefix is the marker
        // (`escape_parser.zig:625`):
        // the paste opens, and its bytes are content.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b\x1b[200~\x03" {
            decoder.feed(*byte, now, &mut out);
        }
        assert!(
            decoder.pasting(),
            "the prefixed start marker opened no paste"
        );
        assert_eq!(
            out,
            vec![Input::Action(Action::PasteStart), Input::PasteByte(0x03)]
        );
    }

    #[test]
    fn a_report_behind_a_second_escape_gives_the_first_back_as_the_escape_key() {
        // A report is not a key, and fx's key decoder never sees one behind
        // a prefix: with theme reports on, the monitor sees every byte first
        // (`terminalInputOwner`, `src/ui/input/runtime.zig:46-55`;
        // `main.zig:3127-3134@481104fd`), hands a lone `ESC` on when a second
        // arrives (`theme_monitor.zig:85-88`) and keeps the report
        // (`:96-105`, `:123-146`). So the user's Escape in front of a report
        // is the Escape key, and the report is the report: here the
        // background notification and a string a terminal volunteers.
        assert_eq!(
            decode(b"\x1b\x1b[?997;1n"),
            vec![
                Input::Action(Action::Escape),
                Input::Report(super::super::theme::Mode::Dark)
            ]
        );
        assert_eq!(
            decode(b"\x1b\x1b]11;rgb:0000/0000/0000\x07"),
            vec![Input::Action(Action::Escape), Input::Action(Action::Ignore)]
        );
        assert_eq!(typed(b"\x1b\x1b]11;rgb:0000/0000/0000\x07"), "");
    }

    #[test]
    fn a_control_behind_the_prefix_is_one_ignore_and_leaves_nothing_pending() {
        // `ESC ESC` and a control is fx's `.ignore`, the control with it
        // (`terminal_action_decoder.zig:92-101@481104fd`), and the stage is
        // over (`escape_parser.zig:556-559`): the quiet after it resolves no
        // Escape, and the next byte is its own key.
        let start = Instant::now();
        for control in [0x03u8, 0x02, 0x09] {
            let mut decoder = Decoder::new();
            let mut out = Vec::new();
            for byte in [0x1b, 0x1b, control] {
                decoder.feed(byte, start, &mut out);
            }
            decoder.flush(start + Decoder::ESC_TIMEOUT * 2, &mut out);
            decoder.feed(b'x', start + Decoder::ESC_TIMEOUT * 2, &mut out);
            assert_eq!(
                out,
                vec![Input::Action(Action::Ignore), Input::Text('x')],
                "ESC ESC {control:#04x}"
            );
        }
    }

    #[test]
    fn an_escape_inside_a_prefixed_sequence_starts_a_bare_one() {
        // fx drops the prefix when an ESC arrives inside a pending CSI or SS3
        // and starts a bare stage, with no event for the one abandoned
        // (`escape_parser.zig:492-498`, `terminal_action_decoder.zig:84-88
        // @481104fd`): `ESC ESC [ ESC [ A` is `cursor_up`. Here the abandoned
        // sequence is one `Ignore` first (`intruded`), as it is without the
        // prefix (`ESC [ ESC [ A`): a keystroke with no binding, which no
        // surface acts on and no gesture counts. The key is fx's.
        assert_eq!(
            decode(b"\x1b\x1b[\x1b[A"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Up)]
        );
        assert_eq!(
            decode(b"\x1b\x1bO\x1b[D"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Left)]
        );
        assert_eq!(
            decode(b"\x1b[\x1b[A"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Up)]
        );
    }

    #[test]
    fn a_leading_zero_in_a_cursor_keys_modifier_is_the_number_up_to_three_digits() {
        // fx's modifier field is its digits' number, a leading zero and all
        // (`appendCsiDigitSaturating`, `escape_parser.zig:19-23`; `:662-666`,
        // `:722@481104fd`). Here it is too, within three digits; a fourth is
        // no key, where fx reads the number (`modifier`, `docs/parity.md`).
        assert_eq!(
            decode(b"\x1b[1;05C"),
            vec![Input::Action(Action::WordRight)]
        );
        assert_eq!(
            decode(b"\x1b[1;005C"),
            vec![Input::Action(Action::WordRight)]
        );
        assert_eq!(
            decode(b"\x1b[1;069H"),
            vec![Input::Action(Action::DraftStart { shifted: false })]
        );
        for stream in [&b"\x1b[1;0005C"[..], b"\x1b[1;0069H"] {
            assert_eq!(
                decode(stream),
                vec![Input::Action(Action::Ignore)],
                "{stream:?}"
            );
        }
    }

    #[test]
    fn the_pair_resolves_at_fxs_30_ms_and_a_lone_esc_at_xfxs_50() {
        // fx times two stages: its monitor holds a lone ESC 75 ms
        // (`theme_monitor.zig:7`, `:85-93@481104fd`) and hands a second one to
        // its decoder at once, whose stage resolves after 30 ms
        // (`main.zig:187`). The pair's stage is copied here (the decoder's
        // `PAIR_TIMEOUT`): 30 ms after `ESC ESC` with nothing
        // behind it, one Escape, and one lone ESC still pending. A lone ESC's
        // hold is not: one quiet of [`Decoder::ESC_TIMEOUT`], 50 ms, where fx
        // holds it 75 ms; that is ESC-MONITOR-TIMING's, and rows 2 and 3 below
        // are pinned as xfx reads them for it to flip. fx's results, in the
        // comments: rows 2 and 3 from the monitor's source, rows 1 and 4 also
        // assuming one of fx's loop turns read its clock between 30 and 40 ms
        // -- its poll waits at most 8 ms (`main.zig:174`, `:189-207`), so what
        // can push that read past 40 ms is more than about 2 ms of the same
        // turn's work between it (`main.zig:2975`) and the poll
        // (`event_loop.zig:92`): the worker's and pacer's ticks, collected
        // bytes -- inferred, not measured.
        let ms = Duration::from_millis;
        assert!(ms(40) < Decoder::ESC_TIMEOUT && ms(60) > Decoder::ESC_TIMEOUT);
        let start = Instant::now();
        // Feeds each (offset, bytes) at its offset, the loop's flush first
        // at each, as the shell's turn does, and a last flush long after.
        let run = |schedule: &[(u64, &[u8])]| {
            let mut decoder = Decoder::new();
            let mut out = Vec::new();
            for (offset, bytes) in schedule {
                let now = start + ms(*offset);
                decoder.flush(now, &mut out);
                for byte in *bytes {
                    decoder.feed(*byte, now, &mut out);
                }
            }
            decoder.flush(start + ms(1000), &mut out);
            out
        };
        let escape = || Input::Action(Action::Escape);
        // The four rows, compared at once so that a failure shows every
        // row's reading:
        // - row 1, `ESC ESC` then `[ A` 40 ms later. fx: Escape (its
        //   decoder's stage, resolved at 30 ms), then Up (the monitor's held
        //   ESC with `[ A`). xfx the same: the pair's stage resolves one
        //   Escape at 30 ms and keeps one ESC, which `[ A` follows;
        // - row 2, Escape then `ESC [ A` 60 ms later. fx: `paragraph_up` --
        //   the monitor still holds the first ESC and puts it in front of
        //   `[ A`, behind the second. xfx: Escape, then Up (a lone ESC's
        //   50 ms);
        // - row 3, Escape then CR 60 ms later. fx: Alt-Enter, the held ESC
        //   with CR (`insert_newline`, `escape_parser.zig:515-520`). xfx:
        //   Escape, then Submit;
        // - row 4, `ESC ESC` then Ctrl-C 40 ms later. fx: Escape (the
        //   decoder's stage at 30 ms), then the held ESC with Ctrl-C, a bare
        //   ESC and a control: Escape and Cancel
        //   (`terminal_action_decoder.zig:92-101`). xfx the same, through the
        //   kept ESC and its replay.
        let rows: Vec<Vec<Input>> = vec![
            run(&[(0, b"\x1b\x1b"), (40, b"[A")]),
            run(&[(0, b"\x1b"), (60, b"\x1b[A")]),
            run(&[(0, b"\x1b"), (60, b"\r")]),
            run(&[(0, b"\x1b\x1b"), (40, &[0x03])]),
        ];
        assert_eq!(
            rows,
            vec![
                vec![escape(), Input::Action(Action::Up)],
                vec![escape(), Input::Action(Action::Up)],
                vec![escape(), Input::Action(Action::Submit)],
                vec![escape(), escape(), Input::Action(Action::Cancel)],
            ]
        );
    }

    #[test]
    fn the_pairs_stage_is_30_ms_from_the_second_esc_and_keeps_one_esc() {
        // The pair's stage, copied from fx's decoder (`main.zig:187`;
        // `terminal_action_decoder.zig:42-44`, `:174-192@481104fd`): its
        // edges, its clock, and what it leaves pending.
        let ms = Duration::from_millis;
        let start = Instant::now();
        let run = |schedule: &[(u64, &[u8])]| {
            let mut decoder = Decoder::new();
            let mut out = Vec::new();
            for (offset, bytes) in schedule {
                let now = start + ms(*offset);
                decoder.flush(now, &mut out);
                for byte in *bytes {
                    decoder.feed(*byte, now, &mut out);
                }
            }
            decoder.flush(start + ms(1000), &mut out);
            out
        };
        let escape = || Input::Action(Action::Escape);
        // Inside the pair's 30 ms the pair is still a prefix: `[ A` at 29 ms
        // is one prefixed Up, Ctrl-C one Ignore; at 30 ms the stage has
        // resolved and they are row 1's and row 4's.
        assert_eq!(
            run(&[(0, b"\x1b\x1b"), (29, b"[A")]),
            vec![Input::Action(Action::ParagraphUp)]
        );
        assert_eq!(
            run(&[(0, b"\x1b\x1b"), (29, &[0x03])]),
            vec![Input::Action(Action::Ignore)]
        );
        assert_eq!(
            run(&[(0, b"\x1b\x1b"), (30, b"[A")]),
            vec![escape(), Input::Action(Action::Up)]
        );
        assert_eq!(
            run(&[(0, b"\x1b\x1b"), (30, &[0x03])]),
            vec![escape(), escape(), Input::Action(Action::Cancel)]
        );
        // The pair's clock is the second ESC's: with fx's monitor holding
        // the first, the second reaches fx's decoder at its ground stage,
        // which starts the clock (`beginEscape`,
        // `terminal_action_decoder.zig:42-44`, `:186-192`). `ESC`, `ESC` 20 ms
        // later, `[ A` 20 ms after that is still one prefixed Up.
        assert_eq!(
            run(&[(0, b"\x1b"), (20, b"\x1b"), (40, b"[A")]),
            vec![Input::Action(Action::ParagraphUp)]
        );
        // A third ESC starts it again (`:84-88`, an ESC while a stage is
        // pending): `ESC ESC`, a third 20 ms later, `[ A` 20 ms after that
        // is still one prefixed Up.
        assert_eq!(
            run(&[(0, b"\x1b\x1b"), (20, b"\x1b"), (40, b"[A")]),
            vec![Input::Action(Action::ParagraphUp)]
        );
        // And the pair with nothing behind it: one Escape at 30 ms, the
        // other at the kept ESC's 50 ms -- its clock, too, from the second
        // ESC, where fx's monitor restarts its hold (`theme_monitor.zig:85-88`).
        // Two in all, the count fx gives.
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(0x1b, start, &mut out);
        decoder.flush(start + ms(29), &mut out);
        assert!(out.is_empty(), "{out:?}");
        decoder.flush(start + ms(30), &mut out);
        assert_eq!(out, vec![escape()], "the pair's stage at 30 ms");
        decoder.flush(start + ms(49), &mut out);
        assert_eq!(out, vec![escape()], "the kept ESC before its quiet");
        decoder.flush(start + ms(50), &mut out);
        assert_eq!(out, vec![escape(), escape()], "the kept ESC at its quiet");
        decoder.flush(start + ms(1000), &mut out);
        assert_eq!(out, vec![escape(), escape()], "a third Escape");
        // The same with the two ESCs 20 ms apart: both steps count from the
        // second, so one Escape at 50 ms and the other at 70 ms, cumulative
        // 0, 1, 1, 2 at 49, 50, 69, 70, and no more after.
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(0x1b, start + ms(20), &mut out);
        for (at, count) in [(49, 0), (50, 1), (69, 1), (70, 2), (1000, 2)] {
            decoder.flush(start + ms(at), &mut out);
            assert_eq!(out.len(), count, "at {at} ms: {out:?}");
            assert!(out.iter().all(|event| *event == escape()), "{out:?}");
        }
    }

    #[test]
    fn an_unknown_csi_is_discarded_and_never_becomes_a_phantom_escape() {
        // terminal_action_decoder.zig test :342-360
        assert_eq!(decode(b"\x1b[>4;2m"), vec![Input::Action(Action::Ignore)]);
        let long: Vec<u8> = b"\x1b["
            .iter()
            .copied()
            .chain(std::iter::repeat_n(b'0', 64))
            .collect();
        let events = decode(&long);
        assert!(
            events
                .iter()
                .all(|event| *event != Input::Action(Action::Escape)),
            "a bounded discard produced an Escape: {events:?}"
        );
    }

    #[test]
    fn a_byte_no_sequence_can_carry_is_not_eaten_by_one() {
        // Everything between `CSI` and its final byte is printable ASCII, so a
        // C0 arriving mid-sequence is a keystroke and not part of it. The
        // sequence is abandoned as unknown and the keystroke survives: a
        // Ctrl-C the user typed is a Ctrl-C whatever the terminal was in the
        // middle of saying.
        for stream in [&b"\x1b[1\x03"[..], &b"\x1bO\x03"[..]] {
            assert_eq!(
                decode(stream),
                vec![Input::Action(Action::Ignore), Input::Action(Action::Cancel)],
                "{stream:?}"
            );
        }
        // And after the bound has already given up on the sequence.
        let long: Vec<u8> = b"\x1b["
            .iter()
            .copied()
            .chain(std::iter::repeat_n(b'0', 40))
            .chain(std::iter::once(0x03))
            .collect();
        assert_eq!(
            decode(&long).last(),
            Some(&Input::Action(Action::Cancel)),
            "a keystroke was eaten by a sequence the decoder had already \
             stopped reading"
        );
    }

    #[test]
    fn a_truncated_scalar_does_not_eat_the_key_that_interrupted_it() {
        // `0xed` promises two continuation bytes and `0x03` is not one of
        // them. The half-scalar is dropped -- there is no character in it --
        // and the byte that ended it is decoded on its own.
        assert_eq!(decode(&[0xed, 0x03]), vec![Input::Action(Action::Cancel)]);
    }

    #[test]
    fn a_sequence_that_never_ends_gives_the_keyboard_back() {
        // The other half of the bound: an unbounded discard hands the keyboard
        // to a terminal that emits parameters and never a final byte, because
        // every keystroke after it is read as more of a sequence that is never
        // going to finish.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[".iter().chain(std::iter::repeat_n(&b'0', 128)) {
            decoder.feed(*byte, now, &mut out);
        }
        out.clear();
        decoder.feed(b'a', now, &mut out);
        assert_eq!(
            out,
            vec![Input::Text('a')],
            "a keystroke after an unterminated sequence was eaten by it"
        );
    }

    #[test]
    fn a_bare_escape_followed_by_a_control_byte_emits_both_in_order() {
        // terminal_action_decoder.zig:105-114 -- the replay is why Esc keeps
        // its meaning when the byte after it is not part of a sequence.
        assert_eq!(
            decode(&[0x1b, 0x03]),
            vec![Input::Action(Action::Escape), Input::Action(Action::Cancel)]
        );
    }

    #[test]
    fn alt_backspace_deletes_a_word_instead_of_firing_two_escapes() {
        // The one carve-out in the replay rule, and it is a safety property
        // rather than a nicety. `ESC 0x7f` is how every terminal in use spells
        // Alt-Backspace, and the replay would decode one keystroke as
        // `Escape` + `Backspace` -- so two Alt-Backspaces are two Escapes
        // inside the double-Esc window, and the gesture that clears the
        // composer would fire on a keystroke whose whole purpose is to delete
        // one word and keep the rest.
        assert_eq!(
            decode(&[0x1b, 0x7f]),
            vec![Input::Action(Action::DeleteWordBackward)]
        );
        assert_eq!(
            decode(&[0x1b, 0x7f, 0x1b, 0x7f]),
            vec![
                Input::Action(Action::DeleteWordBackward),
                Input::Action(Action::DeleteWordBackward)
            ],
            "two Alt-Backspaces armed the composer-clearing gesture"
        );
        // `ESC 0x08` is the same key on a terminal whose Backspace sends
        // `C-h` (`escape_parser.zig` at `c1db919`, :549).
        assert_eq!(
            decode(&[0x1b, 0x08]),
            vec![Input::Action(Action::DeleteWordBackward)]
        );
        // And the replay itself is untouched for every other byte in that
        // position, which is what keeps this a carve-out rather than a repeal.
        assert_eq!(
            decode(&[0x1b, 0x02]),
            vec![
                Input::Action(Action::Escape),
                Input::Action(Action::ComposerLeft)
            ]
        );
    }

    #[test]
    fn a_lone_escape_resolves_only_after_the_quiet_timeout() {
        let mut decoder = Decoder::new();
        let start = Instant::now();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        assert!(out.is_empty(), "Esc resolved before the timeout: {out:?}");
        decoder.flush(start + Duration::from_millis(10), &mut out);
        assert!(out.is_empty());
        decoder.flush(start + Decoder::ESC_TIMEOUT, &mut out);
        assert_eq!(out, vec![Input::Action(Action::Escape)]);
    }

    #[test]
    fn the_emacs_control_table_is_ported_verbatim() {
        // shortcuts.zig:11-30
        for (byte, action) in [
            (0x01, Action::Home),
            (0x05, Action::End),
            (0x02, Action::ComposerLeft),
            (0x06, Action::ComposerRight),
            (0x04, Action::Eof),
            // `C-k` and `C-j` are the kill and the newline in the composer,
            // and walk a menu that is up, so they decode to their keys
            // (`Action::ControlK`, `Action::ControlJ`).
            (0x0b, Action::ControlK),
            (0x15, Action::KillToStart),
            (0x17, Action::DeleteWordLeft),
            (0x0c, Action::Redraw),
            (0x0a, Action::ControlJ),
            (0x0d, Action::Submit),
            (0x03, Action::Cancel),
            (0x7f, Action::Backspace),
            (0x08, Action::Backspace),
        ] {
            assert_eq!(
                decode(&[byte]),
                vec![Input::Action(action)],
                "byte {byte:#04x}"
            );
        }
    }

    #[test]
    fn one_byte_produces_at_most_one_event() {
        // input_action.zig:143-160. The escape replay above is the one
        // documented pair, and it is two events for *two* bytes.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        for byte in b"\x1b[1;5Cabc\x1b[200~x\x1b[201~" {
            let mut out = Vec::new();
            decoder.feed(*byte, now, &mut out);
            assert!(out.len() <= 1, "byte {byte:#04x} produced {out:?}");
        }
    }

    #[test]
    fn text_arrives_as_characters_and_multibyte_utf8_is_assembled() {
        assert_eq!(decode("a".as_bytes()), vec![Input::Text('a')]);
        assert_eq!(decode("한".as_bytes()), vec![Input::Text('한')]);
        // A partial sequence produces nothing until it completes, and an
        // invalid one is dropped rather than becoming a replacement character
        // the user did not type (`text_scalar.zig:146-180`).
        assert_eq!(decode(&[0xff]), vec![]);
    }

    #[test]
    fn between_the_paste_markers_every_byte_is_content() {
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~a\x03\x1b[Ab\x1b[201~" {
            decoder.feed(*byte, now, &mut out);
        }
        let inner: Vec<Input> = out
            .into_iter()
            .filter(|event| !matches!(event, Input::Action(Action::PasteStart | Action::PasteEnd)))
            .collect();
        assert!(
            inner
                .iter()
                .all(|event| matches!(event, Input::PasteByte(_))),
            "a pasted control byte was decoded as a key: {inner:?}"
        );
    }

    // --- the control policy (BINDING, `progress.md` "T10 control policy") ---

    #[test]
    fn every_control_byte_and_del_decodes_to_its_exact_row() {
        // The whole C0 range plus DEL, one row each, asserted as an exact
        // equality. A test that only sampled the range, or only asserted that
        // nothing became text, would pass with a binding flipped -- `0x11`
        // answering `Cancel` is as wrong as `0x09` answering `Text`, and only
        // an exhaustive table says so. `0x09` is `Tab` and not `Ignore`: the
        // approval panel walks its choices with it, and the composer has no
        // binding for it, so it is still a keystroke that types nothing.
        let named = [
            (0x01u8, Action::Home),
            (0x02, Action::ComposerLeft),
            (0x03, Action::Cancel),
            (0x04, Action::Eof),
            (0x05, Action::End),
            (0x06, Action::ComposerRight),
            (0x08, Action::Backspace),
            (0x09, Action::Tab),
            (0x0a, Action::ControlJ),
            (0x0b, Action::ControlK),
            (0x0c, Action::Redraw),
            (0x0d, Action::Submit),
            (0x0e, Action::HistoryNext),
            (0x0f, Action::ToggleTranscript),
            (0x10, Action::ControlP),
            (0x15, Action::KillToStart),
            (0x16, Action::PasteImage),
            (0x17, Action::DeleteWordLeft),
            (0x19, Action::Yank),
            (0x1f, Action::Undo),
            (0x7f, Action::Backspace),
        ];
        for byte in (0x00u8..=0x1f).chain(std::iter::once(0x7f)) {
            let expected = if byte == 0x1b {
                // ESC is the one byte that resolves on the clock rather than on
                // arrival, so on its own it is not an event yet.
                Vec::new()
            } else {
                let action = named
                    .iter()
                    .find(|(named, _)| *named == byte)
                    .map_or(Action::Ignore, |(_, action)| *action);
                vec![Input::Action(action)]
            };
            assert_eq!(
                decode(&[byte]),
                expected,
                "byte {byte:#04x} does not decode to its row: a control is a \
                 binding or it is `Ignore`, and never text"
            );
        }
    }

    #[test]
    fn the_two_history_keys_are_bindings_rather_than_arrow_keys() {
        // `C-p` and `C-n` are the recall on every shell that has one, and they
        // are **unconditional** here in a way the arrow keys are not: an arrow
        // is the composer's until the caret has nowhere left to go
        // (`super::shell`), so a decoder that answered these two with `Up` and
        // `Down` would make the recall unreachable from the middle of a
        // multi-row draft -- which is exactly the draft a user reaches for it
        // from.
        assert_eq!(decode(&[0x10]), vec![Input::Action(Action::ControlP)]);
        assert_eq!(decode(&[0x0e]), vec![Input::Action(Action::HistoryNext)]);
        assert_ne!(
            decode(&[0x10]),
            decode(b"\x1b[A"),
            "the recall key decodes to the same action the up arrow does"
        );
        assert_ne!(
            decode(&[0x0e]),
            decode(b"\x1b[B"),
            "the recall key decodes to the same action the down arrow does"
        );
    }

    #[test]
    fn a_c1_control_spelled_in_utf8_is_not_text_either() {
        // U+0085 is one keystroke away from being a line break the terminal
        // obeys, and it arrives as two perfectly valid UTF-8 bytes.
        assert_eq!(
            decode("\u{85}".as_bytes()),
            vec![Input::Action(Action::Ignore)]
        );
        assert_eq!(
            decode("\u{9b}".as_bytes()),
            vec![Input::Action(Action::Ignore)]
        );
    }

    // --- paste: content, in order, and bounded ---

    #[test]
    fn a_broken_end_marker_prefix_comes_back_as_content_in_order() {
        // The bytes of an unfinished `ESC [ 2 0 1 ~` are held back, because a
        // marker that arrives one byte at a time must not be typed into the
        // composer. When the prefix breaks they were content after all, and
        // they come out ahead of the byte that broke it.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~\x1b[2X\x1b[201~" {
            decoder.feed(*byte, now, &mut out);
        }
        deliver(&mut decoder, &mut out);
        assert_eq!(
            out,
            vec![
                Input::Action(Action::PasteStart),
                Input::PasteByte(0x1b),
                Input::PasteByte(b'['),
                Input::PasteByte(b'2'),
                Input::PasteByte(b'X'),
                Input::Action(Action::PasteEnd),
            ]
        );
    }

    #[test]
    fn a_prefix_broken_by_another_escape_still_finds_the_end_marker() {
        // Pasted text ending in `ESC [ 2` immediately before the real end
        // marker. The byte that breaks the prefix opens one of its own, and a
        // decoder that did not notice would never see the marker at all: the
        // paste would stay open and every keystroke after it would be content.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~\x1b[2\x1b[201~" {
            decoder.feed(*byte, now, &mut out);
        }
        deliver(&mut decoder, &mut out);
        assert_eq!(
            out,
            vec![
                Input::Action(Action::PasteStart),
                Input::PasteByte(0x1b),
                Input::PasteByte(b'['),
                Input::PasteByte(b'2'),
                Input::Action(Action::PasteEnd),
            ]
        );
        assert!(!decoder.pasting(), "the paste never ended");
    }

    #[test]
    fn no_stream_produces_more_events_than_it_has_bytes() {
        // The honest form of the one-byte invariant. Two cases hand out more
        // than one event for a single byte -- the escape replay, and the flush
        // of a broken paste-end prefix -- and both are paid for by bytes that
        // produced none, so the total never grows.
        for stream in [
            b"\x1b[200~\x1b[2X\x1b[201~".to_vec(),
            b"\x1b\x03\x1b\x1b\x1b[201~".to_vec(),
            b"\x1b[200~\x1b[201".to_vec(),
            "\x1b[1;5C한\x1b[200~a\x1b[201~\x04".as_bytes().to_vec(),
        ] {
            let mut decoder = Decoder::new();
            let now = Instant::now();
            let mut out = Vec::new();
            for byte in &stream {
                decoder.feed(*byte, now, &mut out);
            }
            deliver(&mut decoder, &mut out);
            assert!(
                out.len() <= stream.len(),
                "{} bytes produced {} events: {out:?}",
                stream.len(),
                out.len()
            );
        }
    }

    /// A deterministic byte source: xorshift64\*, seeded per case.
    ///
    /// Written out rather than pulled in, because a decoder property that only
    /// holds when an external generator is present is a property that stops
    /// being checked the first time the dependency is trimmed. Same seeds,
    /// same streams, on every machine and every run.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> u64 {
            let mut state = self.0;
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            self.0 = state;
            state.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
    }

    #[test]
    fn the_cumulative_bound_holds_at_every_prefix_of_deterministic_noise() {
        // The invariant, checked where hand-written cases cannot reach: the
        // overlaps. An intruding byte inside a sequence that is inside a paste
        // whose end-marker prefix is half-matched, with a timeout flush landing
        // between two bytes of it -- each one is accounted for on its own
        // above, and this is what says the accounting composes.
        //
        // The alphabet is weighted towards the bytes that make those overlaps
        // happen: uniform noise is almost all `Ignore` and would exercise
        // nothing.
        const ALPHABET: &[u8] = b"\x1b[O~;0123456789ABCDHFmx \x03\x04\x0d\x7f\xed\x80\xc2\x85";
        // Across every seed: input that arrived inside a settled paste's
        // quarantine, which any one seed may happen to miss.
        let mut quarantines = 0usize;
        for seed in 1..=64u64 {
            let mut noise = Noise(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut decoder = Decoder::new();
            let start = Instant::now();
            let mut out = Vec::new();
            let mut fed = 0usize;
            let mut behind = 0usize;
            let mut quarantined = 0usize;
            // The time of each check that found nothing, which is all a
            // quarantine reads.
            let mut clock = start;
            for step in 0..512 {
                let roll = noise.next();
                let bytes: &[u8] = match roll % 16 {
                    0 => b"\x1b[200~",
                    1 => b"\x1b[201~",
                    2 => b"\x1b[2",
                    3 => b"\x1b[0200~",
                    _ => {
                        let at = usize::try_from(roll >> 8).unwrap_or(0) % ALPHABET.len();
                        &ALPHABET[at..=at]
                    }
                };
                for byte in bytes {
                    decoder.feed(*byte, start, &mut out);
                    fed += 1;
                    assert!(
                        out.len() <= fed,
                        "seed {seed} step {step}: {fed} bytes produced {} events",
                        out.len()
                    );
                }
                // A tick, sometimes past the escape timeout. The `Escape` a
                // flush emits is paid for by the ESC byte that produced none,
                // so it cannot break the bound either.
                if roll.is_multiple_of(5) {
                    decoder.flush(start + Decoder::ESC_TIMEOUT * 2, &mut out);
                    assert!(
                        out.len() <= fed,
                        "seed {seed} step {step}: a flush pushed the events past \
                         the {fed} bytes that were fed"
                    );
                }
                // And the end of a delivery, half the time, on bits the chunk
                // was not chosen by: right behind an end marker, a paste with
                // nothing behind it; a chunk later, one with input behind it.
                // The `PasteEnd` either owes is paid for by the marker.
                if (roll >> 6).is_multiple_of(2) {
                    match deliver_at(&mut decoder, &mut out, clock) {
                        Delivery::Pasted { dropped: 1.. } => behind += 1,
                        Delivery::Ignored { .. } => quarantined += 1,
                        _ => {}
                    }
                    // And, half of those times, the input then stays quiet
                    // long enough to end a paste's quarantine. The warning a
                    // quarantine owes is no event, so it cannot break the bound.
                    if (roll >> 9).is_multiple_of(2) {
                        clock += Decoder::PASTE_QUIET;
                        deliver_at(&mut decoder, &mut out, clock);
                    }
                    assert!(
                        out.len() <= fed,
                        "seed {seed} step {step}: a delivery's end pushed the events \
                         past the {fed} bytes that were fed"
                    );
                }
            }
            // And the control policy over the same streams: whatever the noise
            // spelled, none of it arrived as a control character in the text.
            assert!(
                !out.iter()
                    .any(|event| matches!(event, Input::Text(text) if text.is_control())),
                "seed {seed}: a control scalar was decoded as text"
            );
            // A property test that stopped reaching the interesting states
            // would keep passing and say nothing, so each stream states what it
            // covered. Floors well under what the generator produces, not exact
            // counts: this is a vacuousness guard, not a change detector.
            let counted =
                |wanted: &dyn Fn(&Input) -> bool| out.iter().filter(|e| wanted(e)).count();
            let pasted = counted(&|event| matches!(event, Input::PasteByte(_)));
            let opened = counted(&|event| *event == Input::Action(Action::PasteStart));
            let closed = counted(&|event| *event == Input::Action(Action::PasteEnd));
            let ignored = counted(&|event| *event == Input::Action(Action::Ignore));
            let typed = counted(&|event| matches!(event, Input::Text(_)));
            quarantines += quarantined;
            assert!(
                pasted >= 100
                    && opened >= 5
                    && closed >= 1
                    && behind >= 1
                    && ignored >= 5
                    && typed >= 30,
                "seed {seed} exercised too little to mean anything: {pasted} pasted \
                 bytes, {opened} opened, {closed} closed, {behind} with input behind, {ignored} \
                 ignored, {typed} typed, {quarantined} quarantines that dropped input"
            );
        }
        assert!(
            quarantines >= 16,
            "the noise reached a settled paste's quarantine {quarantines} times"
        );
    }

    #[test]
    fn the_paste_flag_is_set_from_the_start_marker_to_the_end_of_the_delivery() {
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        assert!(!decoder.pasting());
        for byte in b"\x1b[200~" {
            decoder.feed(*byte, now, &mut out);
        }
        assert!(decoder.pasting(), "the start marker did not open a paste");
        decoder.feed(0x03, now, &mut out);
        assert!(decoder.pasting());
        for byte in b"\x1b[201~" {
            decoder.feed(*byte, now, &mut out);
        }
        // Behind its end marker the paste still owns the input, until the
        // delivery that carried the marker is over.
        assert!(
            decoder.pasting(),
            "the end marker gave the input back early"
        );
        assert_eq!(
            deliver(&mut decoder, &mut out),
            Delivery::Pasted { dropped: 0 }
        );
        assert!(
            !decoder.pasting(),
            "the delivery's end did not close the paste"
        );
    }

    // --- a paste ends with its delivery (fx v0.0.16, `paste_framing.zig:58-165@481104fd`) ---

    /// `reads` fed one after another as **one** delivery, and then its end.
    fn delivered(reads: &[&[u8]]) -> (Vec<Input>, Delivery) {
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for read in reads {
            for byte in *read {
                decoder.feed(*byte, now, &mut out);
            }
        }
        let delivery = deliver(&mut decoder, &mut out);
        assert!(!decoder.pasting(), "a settled paste still owns the input");
        (out, delivery)
    }

    /// What a paste of `new` leaves before its delivery says how it ended.
    fn pasted_new() -> Vec<Input> {
        vec![
            Input::Action(Action::PasteStart),
            Input::PasteByte(b'n'),
            Input::PasteByte(b'e'),
            Input::PasteByte(b'w'),
        ]
    }

    /// What a paste of `new` that stands leaves: its bytes, then its end --
    /// and nothing else, whatever arrived behind its marker.
    fn kept_new() -> Vec<Input> {
        let mut kept = pasted_new();
        kept.push(Input::Action(Action::PasteEnd));
        kept
    }

    #[test]
    fn an_enter_in_the_read_that_ended_a_paste_keeps_the_paste_and_is_never_a_key() {
        // fx v0.0.16's capture (`fx-p5-input-paste-40x120-paste-enter`): one
        // buffer, the paste and an Enter behind it. The Enter is the
        // clipboard's, so it is not `Submit`; the paste it followed stands
        // (`app_input_runtime.zig:9420-9431@481104fd`).
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[201~\r"]);
        assert_eq!(
            out,
            kept_new(),
            "the Enter got through, or the paste did not stand"
        );
        assert_eq!(delivery, Delivery::Pasted { dropped: 1 });
    }

    #[test]
    fn a_printable_key_behind_the_end_marker_is_dropped_rather_than_typed() {
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[201~x"]);
        assert_eq!(out, kept_new(), "the byte behind the marker was typed");
        assert_eq!(delivery, Delivery::Pasted { dropped: 1 });
    }

    #[test]
    fn a_quarantine_ends_only_after_two_empty_checks_a_quiet_period_apart() {
        // Quiet is a fact about the queue, not the clock: two checks that found
        // nothing, [`Decoder::PASTE_QUIET`] apart, with no byte fed between
        // them. A byte between them starts the quiet again, and so does a loop
        // that stalled -- a long time between two checks with a read between
        // them is not quiet.
        let quiet = Decoder::PASTE_QUIET;
        let ms = Duration::from_millis(1);
        let mut decoder = Decoder::new();
        let t0 = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[201~" {
            decoder.feed(*byte, t0, &mut out);
        }
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0),
            Delivery::Pasted { dropped: 0 }
        );
        assert!(decoder.quarantined(), "a settled paste is not quarantined");
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + quiet - ms),
            Delivery::Quiet
        );
        assert!(decoder.quarantined(), "the quiet ended before its time");

        // A byte inside it is counted, and owed once at the next check.
        decoder.feed(b'x', t0 + quiet - ms, &mut out);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + quiet + ms),
            Delivery::Ignored {
                dropped: 1,
                again: None
            }
        );
        // That check is where the quiet begins again, so one at the old
        // deadline does not end it.
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + quiet * 2),
            Delivery::Quiet
        );
        assert!(decoder.quarantined(), "a byte did not restart the quiet");

        // A stall: ten seconds between two checks with a byte between them.
        // The byte is said again, more than `PASTE_REPEAT` after the warning.
        decoder.feed(b'y', t0 + quiet * 2, &mut out);
        let stalled = t0 + Duration::from_secs(10);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, stalled),
            Delivery::Ignored {
                dropped: 1,
                again: Some(Hold::Quiet)
            }
        );
        assert!(
            decoder.quarantined(),
            "a stalled loop's check counted as quiet"
        );

        // And then the quiet: the quarantine is over, and a key is a key.
        assert_eq!(
            deliver_at(&mut decoder, &mut out, stalled + quiet),
            Delivery::Quiet
        );
        assert!(
            !decoder.quarantined(),
            "the quiet did not end the quarantine"
        );
        assert_eq!(out, kept_new(), "a quarantined byte was read");
        out.clear();
        decoder.feed(b'\r', stalled + quiet, &mut out);
        assert_eq!(out, vec![Input::Action(Action::Submit)]);
    }

    #[test]
    fn a_paste_s_warning_is_owed_once_whether_its_input_came_before_the_gap_or_after() {
        // Input behind the marker in its own delivery is the paste's warning
        // (`Pasted { dropped }`), and the quarantine's after it owes nothing
        // more; a paste whose delivery had nothing behind it owes it at the
        // first check after its quarantine took a byte, and only then.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[201~\r" {
            decoder.feed(*byte, t0, &mut out);
        }
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0),
            Delivery::Pasted { dropped: 1 }
        );
        decoder.feed(b'\r', t0, &mut out);
        assert_eq!(deliver_at(&mut decoder, &mut out, t0 + ms), Delivery::Quiet);
        assert_eq!(out, kept_new());

        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[201~" {
            decoder.feed(*byte, t0, &mut out);
        }
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0),
            Delivery::Pasted { dropped: 0 }
        );
        assert_eq!(deliver_at(&mut decoder, &mut out, t0 + ms), Delivery::Quiet);
        for byte in b"ab" {
            decoder.feed(*byte, t0 + ms, &mut out);
        }
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms * 2),
            Delivery::Ignored {
                dropped: 2,
                again: None
            }
        );
        decoder.feed(b'c', t0 + ms * 2, &mut out);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms * 3),
            Delivery::Quiet,
            "the warning was owed twice"
        );
        assert_eq!(out, kept_new());
    }

    /// Feeds `bytes`, in order, at `at`.
    fn fed(decoder: &mut Decoder, bytes: &[u8], at: Instant, out: &mut Vec<Input>) {
        for byte in bytes {
            decoder.feed(*byte, at, out);
        }
    }

    /// The first paste of every quarantine case: `new`, settled at `t0` with
    /// nothing behind it, and its quarantine begun.
    fn settled_new(t0: Instant) -> (Decoder, Vec<Input>) {
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(&mut decoder, b"\x1b[200~new\x1b[201~", t0, &mut out);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0),
            Delivery::Pasted { dropped: 0 }
        );
        (decoder, out)
    }

    /// `kept_new`, then `rest`.
    fn kept_new_then(rest: &[Input]) -> Vec<Input> {
        let mut kept = kept_new();
        kept.extend_from_slice(rest);
        kept
    }

    /// `PasteByte` for each of `bytes`.
    fn paste_bytes(bytes: &[u8]) -> Vec<Input> {
        bytes.iter().map(|byte| Input::PasteByte(*byte)).collect()
    }

    /// Whether any of `out` is a key: a character, an action other than a
    /// paste's frame, or anything that is not a paste's content.
    fn any_key(out: &[Input]) -> bool {
        out.iter().any(|event| {
            !matches!(
                event,
                Input::PasteByte(_) | Input::Action(Action::PasteStart | Action::PasteEnd)
            )
        })
    }

    #[test]
    fn a_second_paste_inside_the_quarantine_is_a_paste_across_a_gap_in_its_middle() {
        // opus on PASTE-GAP round 1: a second paste whose start marker lands
        // inside the first one's quarantine had that marker dropped with
        // everything else, so a gap of `PASTE_QUIET` inside the second paste
        // ended the quarantine and the rest of it reached the decoder
        // unframed, its newlines submitting. A start marker there is what fx
        // and the base decode it as after any gap: a paste begins, its bytes
        // are content, and only its own end marker ends it.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"\x1b[200~ab", t0 + ms, &mut out);
        for at in [t0 + ms * 2, t0 + ms * 2 + quiet, t0 + ms * 2 + quiet * 2] {
            deliver_at(&mut decoder, &mut out, at);
        }
        fed(&mut decoder, b"c\rd\x1b[201~", t0 + quiet * 3, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + quiet * 3 + ms);
        assert!(
            !any_key(&out),
            "the rest of the second paste was keys: {out:?}"
        );
        let mut second = vec![Input::Action(Action::PasteStart)];
        second.extend(paste_bytes(b"abc\rd"));
        second.push(Input::Action(Action::PasteEnd));
        assert_eq!(out, kept_new_then(&second));
    }

    #[test]
    fn an_unterminated_paste_begun_inside_the_quarantine_never_becomes_keys() {
        // A start marker with no end marker after it, however long the input
        // is quiet: every byte is its content, as an unterminated paste's is in
        // fx (`paste_framing.zig:502-511@481104fd`) and at the base, never a
        // key.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"\x1b[200~ab", t0 + ms, &mut out);
        for at in [
            t0 + ms * 2,
            t0 + ms * 2 + Decoder::PASTE_QUIET,
            t0 + Duration::from_secs(1),
            t0 + Duration::from_secs(10),
        ] {
            deliver_at(&mut decoder, &mut out, at);
        }
        fed(&mut decoder, b"x\r", t0 + Duration::from_secs(10), &mut out);
        deliver_at(&mut decoder, &mut out, t0 + Duration::from_secs(11));
        assert!(!any_key(&out), "the input after a quiet was keys: {out:?}");
        let mut open = vec![Input::Action(Action::PasteStart)];
        open.extend(paste_bytes(b"abx\r"));
        assert_eq!(out, kept_new_then(&open));
        assert!(decoder.pasting(), "the unterminated paste was closed");
    }

    #[test]
    fn a_start_marker_split_across_the_quiet_holds_the_quarantine() {
        // `ESC [ 2 0` inside the quarantine, then a quiet of `PASTE_QUIET` or
        // more, then `0 ~` and a paste's content: the quarantine must not end
        // with a marker read past its first byte, or `0` and `~` would be
        // typed and the content after them read as keys.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"\x1b[20", t0 + ms, &mut out);
        for at in [t0 + ms * 2, t0 + ms * 2 + quiet, t0 + ms * 2 + quiet * 3] {
            deliver_at(&mut decoder, &mut out, at);
        }
        fed(&mut decoder, b"0~ab\r\x1b[201~", t0 + quiet * 4, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + quiet * 4 + ms);
        assert!(
            !any_key(&out),
            "the split start marker let keys through: {out:?}"
        );
        let mut second = vec![Input::Action(Action::PasteStart)];
        second.extend(paste_bytes(b"ab\r"));
        second.push(Input::Action(Action::PasteEnd));
        assert_eq!(out, kept_new_then(&second));
    }

    #[test]
    fn a_start_marker_inside_a_paste_begun_in_the_quarantine_is_its_content() {
        // Inside a paste only its end marker is read (`pasted`), so a second
        // start marker there is content, not a frame within a frame: the
        // terminal's own end marker closes whatever a clipboard opened, and
        // nothing a clipboard holds can leave a frame open behind it.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"\x1b[200~a\x1b[200~b", t0 + ms, &mut out);
        for at in [t0 + ms * 2, t0 + ms * 2 + quiet, t0 + ms * 2 + quiet * 2] {
            deliver_at(&mut decoder, &mut out, at);
        }
        fed(&mut decoder, b"\x1b[201~", t0 + quiet * 3, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + quiet * 3 + ms);
        let mut second = vec![Input::Action(Action::PasteStart)];
        second.extend(paste_bytes(b"a\x1b[200~b"));
        second.push(Input::Action(Action::PasteEnd));
        assert_eq!(out, kept_new_then(&second));
        assert!(!decoder.pasting(), "the end marker did not close the paste");
    }

    #[test]
    fn a_second_paste_begun_behind_the_first_s_end_marker_stays_dropped_across_a_gap() {
        // The intervening y disqualifies this frame as a continuation.
        // A gap inside the rejected frame must never turn its tail into keys.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(
            &mut decoder,
            b"\x1b[200~new\x1b[201~y\x1b[200~ab",
            t0,
            &mut out,
        );
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0),
            Delivery::Pasted { dropped: 9 }
        );
        for at in [t0 + quiet, t0 + quiet * 2, t0 + quiet * 3] {
            deliver_at(&mut decoder, &mut out, at);
        }
        assert!(decoder.quarantined(), "the quiet ended a paste still open");
        fed(&mut decoder, b"c\rd\x1b[201~", t0 + quiet * 4, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + quiet * 4 + ms);
        deliver_at(&mut decoder, &mut out, t0 + quiet * 5 + ms);
        assert!(!decoder.quarantined(), "the quiet after it did not end it");
        assert_eq!(out, kept_new(), "the second paste was read");
        fed(&mut decoder, b"\r", t0 + quiet * 6, &mut out);
        assert_eq!(out, kept_new_then(&[Input::Action(Action::Submit)]));
    }

    #[test]
    fn a_start_marker_inside_a_paste_being_dropped_is_its_content_and_one_end_closes_it() {
        // A clipboard holding `x ESC[201~ y ESC[200~ a ESC[200~ b`, wrapped by
        // its terminal: two start markers behind the first end marker and one
        // end marker, the terminal's. Inside the paste being dropped only its
        // end marker is looked for, so the second start marker is content and
        // that one end marker closes it; a frame within a frame would leave
        // one open, and the input held, on clipboard content alone.
        let t0 = Instant::now();
        let quiet = Decoder::PASTE_QUIET;
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(
            &mut decoder,
            b"\x1b[200~new\x1b[201~y\x1b[200~a\x1b[200~b\x1b[201~",
            t0,
            &mut out,
        );
        deliver_at(&mut decoder, &mut out, t0);
        deliver_at(&mut decoder, &mut out, t0 + quiet);
        assert!(!decoder.quarantined(), "the input was held by content");
        fed(&mut decoder, b"\r", t0 + quiet * 2, &mut out);
        assert_eq!(out, kept_new_then(&[Input::Action(Action::Submit)]));
    }

    #[test]
    fn an_unterminated_paste_begun_behind_the_first_s_end_marker_never_becomes_keys() {
        let t0 = Instant::now();
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(
            &mut decoder,
            b"\x1b[200~new\x1b[201~y\x1b[200~ab",
            t0,
            &mut out,
        );
        deliver_at(&mut decoder, &mut out, t0);
        for at in [
            t0 + Decoder::PASTE_QUIET,
            t0 + Duration::from_secs(1),
            t0 + Duration::from_secs(10),
        ] {
            deliver_at(&mut decoder, &mut out, at);
        }
        fed(&mut decoder, b"x\r", t0 + Duration::from_secs(10), &mut out);
        deliver_at(&mut decoder, &mut out, t0 + Duration::from_secs(11));
        assert_eq!(out, kept_new(), "the input after a quiet was keys");
        assert!(decoder.quarantined(), "an open paste's quarantine ended");
    }

    #[test]
    fn an_adjacent_start_marker_split_across_drains_continues_the_same_paste() {
        // A marker with no other suffix keeps the original delivery open.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(&mut decoder, b"\x1b[200~new\x1b[201~\x1b[20", t0, &mut out);
        deliver_at(&mut decoder, &mut out, t0);
        for at in [t0 + quiet, t0 + quiet * 3] {
            deliver_at(&mut decoder, &mut out, at);
        }
        fed(&mut decoder, b"0~ab\r\x1b[201~", t0 + quiet * 4, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + quiet * 4 + ms);
        assert!(!any_key(&out), "the split marker let keys through: {out:?}");
        let mut expected = vec![Input::Action(Action::PasteStart)];
        expected.extend(paste_bytes(b"newab\r"));
        expected.push(Input::Action(Action::PasteEnd));
        assert_eq!(out, expected);
    }

    #[test]
    fn input_dropped_before_a_paste_begun_in_the_quarantine_is_still_said() {
        // A key and a second paste's start marker with no check between them:
        // the quarantine the marker ends has dropped the key and not said so
        // yet, and that is owed at the next check -- on its own while the
        // second paste is open, or with it when it ends in the same delivery.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"x\x1b[200~ab", t0 + ms, &mut out);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms * 2),
            Delivery::Ignored {
                dropped: 1,
                again: None
            }
        );
        fed(&mut decoder, b"\x1b[201~", t0 + ms * 3, &mut out);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms * 4),
            Delivery::Pasted { dropped: 0 }
        );

        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"x\x1b[200~ab\x1b[201~", t0 + ms, &mut out);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms * 2),
            Delivery::Pasted { dropped: 1 }
        );
        assert!(!any_key(&out), "{out:?}");
    }

    #[test]
    fn a_lone_escape_in_the_quarantine_is_dropped_once_the_input_is_quiet() {
        // opus on PASTE-GAP round 2: a lone ESC is the first byte of a start
        // marker, so it was held as one, and only a byte after it let the
        // quarantine end -- an Escape pressed in the window held the input
        // through any pause. Once the input has been quiet for `PASTE_QUIET`
        // it was the Escape key, as the stage machine resolves a lone ESC
        // after `ESC_TIMEOUT`: dropped, and the quiet ends the quarantine.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let (mut decoder, mut out) = settled_new(t0);
        decoder.feed(0x1b, t0 + ms, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + ms * 2);
        deliver_at(&mut decoder, &mut out, t0 + ms * 2 + Decoder::PASTE_QUIET);
        assert!(!decoder.quarantined(), "a held Escape outlasted the quiet");
        // The Escape was dropped input, and this quarantine had said nothing:
        // it is said at the next check.
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms * 3 + Decoder::PASTE_QUIET),
            Delivery::Ignored {
                dropped: 1,
                again: None
            }
        );
        fed(
            &mut decoder,
            b"\r",
            t0 + ms * 3 + Decoder::PASTE_QUIET,
            &mut out,
        );
        assert_eq!(out, kept_new_then(&[Input::Action(Action::Submit)]));
    }

    #[test]
    fn a_byte_that_continues_a_held_marker_keeps_it_held_through_a_pause() {
        // gpt6 on PASTE-GAP round 3: `2` after `ESC [` is another prefix of a
        // start marker, not the byte that settles it. `ESC [ 2`, then a quiet
        // of `PASTE_QUIET` and far more: nothing is released. A byte that
        // breaks the sequence, then a pause: released, and none of it a key.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"\x1b[2", t0 + ms, &mut out);
        for at in [
            t0 + ms * 2,
            t0 + ms * 2 + quiet,
            t0 + Duration::from_secs(10),
        ] {
            deliver_at(&mut decoder, &mut out, at);
        }
        assert!(decoder.quarantined(), "a pause released a continued marker");
        let broke = t0 + Duration::from_secs(10) + ms;
        fed(&mut decoder, b"x", broke, &mut out);
        deliver_at(&mut decoder, &mut out, broke);
        deliver_at(&mut decoder, &mut out, broke + quiet);
        assert!(
            !decoder.quarantined(),
            "breaking it and a pause did not end it"
        );
        assert_eq!(out, kept_new(), "a byte of the sequence was a key");
    }

    #[test]
    fn what_option_a_gives_up_a_lone_escape_then_a_gap_then_a_marker_s_tail_is_keys() {
        // The position PASTE-GAP round 3's lone-Escape release gave up, made
        // executable (gpt6 SHOULD 1, opus SHOULD 2 on round 3). A queue-empty
        // gap of `PASTE_QUIET` right after an ESC ends the quarantine, and the
        // ESC is dropped as the Escape key; so what the terminal writes after
        // that gap is decoded as keys. The tail of its own end marker,
        // `[201~`, is five characters -- its `2` answers **Always** at an
        // approval with no draft open (`super::super::approval`'s digits) --
        // and the tail of a second paste's start marker split there is keys
        // too, its newline a Submit. The same class as the 50 ms residual (a
        // terminal pausing inside one paste); a clipboard cannot make the gap.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let quiet = Decoder::PASTE_QUIET;
        let text = |c: char| Input::Text(c);
        for (tail, keys) in [
            (
                &b"[201~"[..],
                vec![text('['), text('2'), text('0'), text('1'), text('~')],
            ),
            (
                &b"[200~ab\r"[..],
                vec![
                    text('['),
                    text('2'),
                    text('0'),
                    text('0'),
                    text('~'),
                    text('a'),
                    text('b'),
                    Input::Action(Action::Submit),
                ],
            ),
        ] {
            let (mut decoder, mut out) = settled_new(t0);
            decoder.feed(0x1b, t0 + ms, &mut out);
            deliver_at(&mut decoder, &mut out, t0 + ms * 2);
            deliver_at(&mut decoder, &mut out, t0 + ms * 2 + quiet);
            assert!(!decoder.quarantined(), "the quiet did not end it");
            fed(&mut decoder, tail, t0 + ms * 3 + quiet, &mut out);
            assert_eq!(out, kept_new_then(&keys), "{tail:?}");
        }
    }

    #[test]
    fn still_says_what_the_quarantine_owes_and_settles_and_ends_nothing() {
        // The read cap's call (`super::super::event_loop`'s `burst`): the first
        // warning, then a repeat `PASTE_REPEAT` after it in the words of the
        // hold, and nothing ended however long it has been -- input is
        // arriving. Before a paste has settled there is nothing to say: the
        // paste and its warning land together at the check that settles it.
        let t0 = Instant::now();
        let ms = Duration::from_millis(1);
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        fed(&mut decoder, b"\x1b[200~new\x1b[201~y", t0, &mut out);
        assert_eq!(decoder.still(t0 + ms), Delivery::Quiet);
        assert_eq!(
            deliver_at(&mut decoder, &mut out, t0 + ms),
            Delivery::Pasted { dropped: 1 }
        );

        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"y", t0 + ms, &mut out);
        assert_eq!(
            decoder.still(t0 + ms * 2),
            Delivery::Ignored {
                dropped: 1,
                again: None
            }
        );
        fed(&mut decoder, b"y", t0 + ms * 3, &mut out);
        assert_eq!(decoder.still(t0 + ms * 3), Delivery::Quiet);
        let later = t0 + ms * 2 + Decoder::PASTE_REPEAT;
        fed(&mut decoder, b"\x1b[", later, &mut out);
        assert_eq!(
            decoder.still(later),
            Delivery::Ignored {
                dropped: 1,
                again: Some(Hold::Marker)
            }
        );
        assert_eq!(
            decoder.still(later + Duration::from_secs(10)),
            Delivery::Quiet
        );
        assert!(decoder.quarantined(), "the read cap ended the quarantine");
        assert_eq!(out, kept_new());
    }

    #[test]
    fn escape_pressed_and_pressed_again_in_the_quarantine_still_lets_the_quiet_end_it() {
        // Each Escape breaks the one held before it and is held in its place,
        // so pressing nothing but Escape never left the marker unread. A tick
        // apart for 200 ms, then nothing: the quiet ends the quarantine, and
        // none of them was a key.
        let tick = super::super::event_loop::TICK;
        let t0 = Instant::now();
        let (mut decoder, mut out) = settled_new(t0);
        let mut at = t0;
        while at < t0 + Duration::from_millis(200) {
            at += tick;
            decoder.feed(0x1b, at, &mut out);
            deliver_at(&mut decoder, &mut out, at);
        }
        deliver_at(&mut decoder, &mut out, at + tick);
        deliver_at(&mut decoder, &mut out, at + tick + Decoder::PASTE_QUIET);
        assert!(!decoder.quarantined(), "Escape alone held the input");
        assert_eq!(out, kept_new(), "an Escape inside the quarantine was a key");
        // And a half-read start marker still holds it through the same pause.
        let (mut decoder, mut out) = settled_new(t0);
        fed(&mut decoder, b"\x1b[", t0 + tick, &mut out);
        deliver_at(&mut decoder, &mut out, t0 + tick * 2);
        deliver_at(&mut decoder, &mut out, t0 + tick * 2 + Decoder::PASTE_QUIET);
        assert!(
            decoder.quarantined(),
            "a half-read marker let the pause end it"
        );
    }

    #[test]
    fn a_quarantine_ends_at_the_first_empty_check_at_or_past_the_quiet() {
        // An idle loop checks every `TICK`, so a quiet quarantine is checked
        // several times before `PASTE_QUIET` has passed. None of those checks
        // restarts the quiet: the first one at or past it ends the quarantine.
        let tick = super::super::event_loop::TICK;
        let t0 = Instant::now();
        let (mut decoder, mut out) = settled_new(t0);
        let mut at = t0;
        let mut before = 0;
        while at + tick < t0 + Decoder::PASTE_QUIET {
            at += tick;
            assert_eq!(deliver_at(&mut decoder, &mut out, at), Delivery::Quiet);
            assert!(decoder.quarantined(), "ended {:?} in", at - t0);
            before += 1;
        }
        assert!(before >= 2, "only {before} checks before the deadline");
        at += tick;
        assert!(at - t0 >= Decoder::PASTE_QUIET);
        assert_eq!(deliver_at(&mut decoder, &mut out, at), Delivery::Quiet);
        assert!(
            !decoder.quarantined(),
            "the checks before the deadline restarted the quiet"
        );
    }

    #[test]
    fn paste_quiet_stays_within_what_was_measured() {
        // Below: the longest refill gap of a pty's queue PASTE-GAP measured,
        // 3.716 ms (`.prd/tui-phase5/receipts/paste-gap/gap-probe.txt`), four
        // times over, so a slower machine's refill is still inside one paste.
        assert!(Decoder::PASTE_QUIET >= Duration::from_micros(3716) * 4);
        // Above: the window -- the quiet and a turn of the loop -- four times
        // over inside the 250 ms the test harnesses wait after a paste before
        // they type again, so paced input in a test is never dropped on a
        // loaded machine. **This 250 is not tied to theirs**: `PASTE_PAUSE` in
        // `tests/support/pty.rs` and in `scripts/smoke-tui.sh` are spelled out
        // separately, neither is visible here, and nothing checks that the
        // three agree -- a change to one is a change to all three by hand.
        let window = Decoder::PASTE_QUIET + super::super::event_loop::TICK;
        assert!(window * 4 <= Duration::from_millis(250));
        // And a repeat of the warning is rarer than a quarantine.
        assert!(Decoder::PASTE_REPEAT > Decoder::PASTE_QUIET);
    }

    #[test]
    fn an_escape_sequence_behind_the_end_marker_is_counted_and_never_decoded() {
        // Not an arrow key, not a second marker, not a new paste: every byte
        // behind the end marker is the same thing (`paste_framing.zig:102-107,
        // 527-546@481104fd`).
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[201~\x1b[A"]);
        assert_eq!(
            out,
            kept_new(),
            "the sequence behind the marker was decoded"
        );
        assert!(
            !out.contains(&Input::Action(Action::Up)),
            "an arrow behind the marker moved something: {out:?}"
        );
        assert_eq!(delivery, Delivery::Pasted { dropped: 3 });

        let behind = b"\x1b[201~/version\r\x1b[200~x\x1b[201~";
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[201~", behind]);
        assert_eq!(out, kept_new(), "a marker behind the marker was obeyed");
        assert_eq!(
            delivery,
            Delivery::Pasted {
                dropped: behind.len()
            }
        );

        // And the machine is at ground again once the paste's quarantine is
        // over. `ESC [` is also how a paste's start marker begins, so it holds
        // the quarantine (round 2): no quiet ends it while a marker is half
        // read. The next byte breaks it, and is dropped with it; once the
        // input has been quiet after that, the same arrow is the arrow.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[201~y\x1b[" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(
            deliver(&mut decoder, &mut out),
            Delivery::Pasted { dropped: 3 }
        );
        assert_eq!(
            out,
            kept_new(),
            "the half sequence behind the marker was read"
        );
        assert_eq!(quiet(&mut decoder, &mut out), Delivery::Quiet);
        assert!(
            decoder.quarantined(),
            "a half-read marker let the quiet end it"
        );
        decoder.feed(b'x', now, &mut out);
        let then = Instant::now() + Decoder::PASTE_QUIET;
        deliver_at(&mut decoder, &mut out, then);
        deliver_at(&mut decoder, &mut out, then + Decoder::PASTE_QUIET);
        assert!(!decoder.quarantined(), "the quiet after the broken marker");
        assert_eq!(out, kept_new(), "the byte that broke the marker was read");
        out.clear();
        for byte in b"\x1b[A" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(out, vec![Input::Action(Action::Up)]);
    }

    #[test]
    fn a_nonadjacent_second_paste_in_the_same_delivery_is_not_taken() {
        // The y before the next start marker rejects the entire suffix.
        let behind = b"y\x1b[200~two\x1b[201~\r";
        let mut bytes = b"\x1b[200~new\x1b[201~".to_vec();
        bytes.extend(behind);
        let (out, delivery) = delivered(&[&bytes]);
        assert_eq!(out, kept_new(), "the second paste or its Enter was taken");
        assert_eq!(
            delivery,
            Delivery::Pasted {
                dropped: behind.len()
            }
        );
    }

    #[test]
    fn a_paste_with_nothing_behind_its_end_marker_stands() {
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[201~"]);
        assert_eq!(out, kept_new());
        assert_eq!(delivery, Delivery::Pasted { dropped: 0 });
    }

    #[test]
    fn a_readiness_gap_behind_an_end_marker_does_not_make_what_follows_keys() {
        // A paste longer than the pty's input queue reaches the decoder as the
        // terminal refills it, so a readiness check can find the queue empty
        // between two of its writes (the PASTE-GAP receipt: 1 022 bytes on
        // macOS, and a paste of 4 KiB through tmux had its CR read as a key in
        // every run). fx settles the paste at that gap and reads the rest as
        // keys (`event_loop.zig:94-119@481104fd`). Whatever arrives before the
        // input has gone quiet is the clipboard's too: not a character, not an
        // Enter, not an arrow.
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[201~" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(
            deliver(&mut decoder, &mut out),
            Delivery::Pasted { dropped: 0 },
            "the paste is settled where fx settles it"
        );
        for byte in b"x\r\x1b[A" {
            decoder.feed(*byte, now, &mut out);
        }
        deliver(&mut decoder, &mut out);
        assert_eq!(out, kept_new(), "the bytes after the gap were read as keys");
    }

    #[test]
    fn an_end_marker_split_across_two_deliveries_is_the_marker_and_the_next_key_a_key() {
        // A marker that lands across two reads -- or two deliveries -- is not
        // input behind the marker: it *is* the marker. The paste stays open
        // over the first delivery's end and stands at the second's, and an
        // Enter once the input has been quiet after that is the user's own key
        // (`paste_framing.zig:161-162,299-312@481104fd`, its test `:502-511`).
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[20" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(deliver(&mut decoder, &mut out), Delivery::Quiet);
        assert!(decoder.pasting(), "a delivery's end closed an open paste");
        for byte in b"1~" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(
            deliver(&mut decoder, &mut out),
            Delivery::Pasted { dropped: 0 }
        );
        assert_eq!(out, kept_new(), "the split marker was taken as content");

        quiet(&mut decoder, &mut out);
        out.clear();
        decoder.feed(b'\r', now, &mut out);
        assert_eq!(deliver(&mut decoder, &mut out), Delivery::Quiet);
        assert_eq!(out, vec![Input::Action(Action::Submit)]);

        // The same marker split across two reads of **one** delivery.
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[2", b"01~"]);
        assert_eq!(out, kept_new());
        assert_eq!(delivery, Delivery::Pasted { dropped: 0 });

        // And split across two deliveries with an Enter behind its second
        // half: the Enter is behind the marker, so it is counted.
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        for byte in b"\x1b[200~new\x1b[2" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(deliver(&mut decoder, &mut out), Delivery::Quiet);
        for byte in b"01~\r" {
            decoder.feed(*byte, now, &mut out);
        }
        assert_eq!(
            deliver(&mut decoder, &mut out),
            Delivery::Pasted { dropped: 1 }
        );
        assert_eq!(
            out,
            kept_new(),
            "the Enter behind a split marker got through"
        );
    }

    #[test]
    fn a_delivery_is_every_read_up_to_the_drain_and_not_one_read() {
        // A read takes at most `BURST_BYTES`, so a paste whose end marker is
        // the last bytes of one read can have its Enter at the start of the
        // next -- the same write, the same delivery. Settling per read would
        // let that Enter through.
        let (out, delivery) = delivered(&[b"\x1b[200~new\x1b[201~", b"\r"]);
        assert_eq!(out, kept_new(), "the Enter one read behind got through");
        assert_eq!(delivery, Delivery::Pasted { dropped: 1 });
    }

    #[test]
    fn an_escape_that_went_quiet_resolves_before_the_byte_that_follows_it() {
        // The loop flushes on every turn, so this is a second lock on the same
        // door: a byte that arrives a timeout later than the ESC cannot be
        // read as part of a sequence with it.
        let mut decoder = Decoder::new();
        let start = Instant::now();
        let mut out = Vec::new();
        decoder.feed(0x1b, start, &mut out);
        decoder.feed(b'[', start + Decoder::ESC_TIMEOUT, &mut out);
        assert_eq!(
            out,
            vec![Input::Action(Action::Escape), Input::Text('[')],
            "a quiet Escape swallowed the keystroke that came after it"
        );
    }

    #[test]
    fn an_unfinished_sequence_is_not_resolved_by_the_timeout() {
        // Only a bare ESC is ambiguous. A `CSI` that has not reached its final
        // byte is a sequence still arriving, and resolving it on a clock would
        // break every arrow key that lands across two reads.
        let mut decoder = Decoder::new();
        let start = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[1" {
            decoder.feed(*byte, start, &mut out);
        }
        decoder.flush(start + Decoder::ESC_TIMEOUT * 4, &mut out);
        assert!(
            out.is_empty(),
            "an arriving sequence was cut short: {out:?}"
        );
        decoder.feed(b';', start, &mut out);
        decoder.feed(b'5', start, &mut out);
        decoder.feed(b'C', start, &mut out);
        assert_eq!(out, vec![Input::Action(Action::WordRight)]);
    }

    #[test]
    fn a_theme_notification_is_a_report_rather_than_a_key() {
        // The two spellings upstream's monitor sends (`theme_monitor.zig:288-289`),
        // and what they have to become here: a `Report`, so that the surfaces
        // which swallow every key they do not bind cannot swallow this. Both
        // directions, because one arm mapped to the wrong mode repaints a light
        // terminal in the dark greys and nothing else in the session notices.
        assert_eq!(
            decode(b"\x1b[?997;1n"),
            vec![Input::Report(super::super::theme::Mode::Dark)]
        );
        assert_eq!(
            decode(b"\x1b[?997;2n"),
            vec![Input::Report(super::super::theme::Mode::Light)]
        );
    }

    #[test]
    fn a_notification_split_across_two_reads_is_still_one_report() {
        // A report is eight bytes of terminal output and nothing makes it
        // arrive in one read: under load the kernel hands over whatever it has.
        // Split, and with a whole `ESC_TIMEOUT` of quiet in between -- which is
        // the clock the decoder does resolve things on -- it is still the one
        // event, and it is still not two keystrokes.
        let mut decoder = Decoder::new();
        let start = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b[?99" {
            decoder.feed(*byte, start, &mut out);
        }
        assert!(out.is_empty(), "half a report became events: {out:?}");
        let later = start + Decoder::ESC_TIMEOUT * 4;
        decoder.flush(later, &mut out);
        assert!(out.is_empty(), "the clock cut a report in half: {out:?}");
        for byte in b"7;2n" {
            decoder.feed(*byte, later, &mut out);
        }
        assert_eq!(
            out,
            vec![Input::Report(super::super::theme::Mode::Light)],
            "a report that arrived in two reads was not one report"
        );
    }

    #[test]
    fn the_same_bytes_inside_a_paste_are_content() {
        // The paste rule is not "every sequence but this one": between the
        // markers there is nothing to decode, so a file carrying the *text* of
        // a theme report pastes as those characters rather than repainting the
        // band. Uninterpreted bytes, exactly as `Ctrl-C` and an arrow key are.
        let events = decode(b"\x1b[200~\x1b[?997;2n\x1b[201~");
        let expected: Vec<Input> = std::iter::once(Input::Action(Action::PasteStart))
            .chain(b"\x1b[?997;2n".iter().map(|byte| Input::PasteByte(*byte)))
            .chain(std::iter::once(Input::Action(Action::PasteEnd)))
            .collect();
        assert_eq!(events, expected);
    }

    #[test]
    fn a_report_the_protocol_does_not_spell_that_way_is_ignored_and_costs_no_keystroke() {
        // Every near miss, and the same two things have to be true of each: it
        // is not a `Report` -- a band repainted on a sequence no terminal sends
        // is a band repainted on noise -- and the key behind it still reaches
        // the composer. The second half is what a decoder that "gave up" by
        // discarding to the next final byte would fail.
        for malformed in [
            // A mode this protocol has no meaning for.
            &b"\x1b[?997;3n"[..],
            // The *query*, echoed back rather than answered.
            b"\x1b[?996;1n",
            // The report with a parameter nobody sends.
            b"\x1b[?997;2;0n",
            // The report without its private marker, which is a different
            // sequence entirely.
            b"\x1b[997;2n",
            // The report with a leading zero, which parses to the same number
            // and is not the spelling.
            b"\x1b[?0997;2n",
        ] {
            let events = decode(&[malformed, b"k"].concat());
            assert_eq!(
                events,
                vec![Input::Action(Action::Ignore), Input::Text('k')],
                "{malformed:?}"
            );
        }
    }

    #[test]
    fn where_the_cursor_is_is_an_answer_only_to_who_asked() {
        // The same bytes are F3 with a modifier, on the first row.
        let key = decode(b"\x1b[1;2R");
        let mut decoder = Decoder::new();
        let now = Instant::now();
        let read = |decoder: &mut Decoder, bytes: &[u8]| {
            let mut out = Vec::new();
            for byte in bytes {
                decoder.feed(*byte, now, &mut out);
            }
            out
        };
        let said = |row, column, screen, since| {
            Input::Cursor(Said {
                cursor: (row, column),
                screen,
                since,
            })
        };
        decoder.expect_cursor();
        assert_eq!(
            read(&mut decoder, b"a\x1b[12;40Rb"),
            [Input::Text('a'), said(12, 40, None, 0), Input::Text('b')]
        );
        assert!(!decoder.expects_cursor());
        assert_eq!(read(&mut decoder, b"\x1b[1;2R"), key);
        // Two questions, and which of them an answer is to.
        decoder.expect_cursor();
        decoder.expect_cursor();
        assert_eq!(
            read(&mut decoder, b"\x1b[3;1R\x1b[4;1R"),
            [said(3, 1, None, 1), said(4, 1, None, 0)]
        );
        // A terminal that says how large it is says it first, of its own
        // question.
        decoder.expect_cursor();
        decoder.expect_cursor();
        let sized = read(
            &mut decoder,
            b"\x1b[8;20;80t\x1b[3;1R\x1b[8;30;100t\x1b[4;1R",
        );
        let ignored = Input::Action(Action::Ignore);
        assert_eq!(
            sized,
            [
                ignored.clone(),
                said(3, 1, Some((20, 80)), 1),
                ignored,
                said(4, 1, Some((30, 100)), 0)
            ]
        );
        decoder.expect_cursor();
        decoder.expect_cursor();
        assert_eq!(
            read(&mut decoder, b"\x1b[8;20;80t\x1b[3;1R\x1b[4;1R").last(),
            Some(&said(4, 1, None, 0))
        );
        // What is no place on a screen is no answer.
        decoder.expect_cursor();
        for odd in [&b"\x1b[R"[..], b"\x1b[0;1R", b"\x1b[1;1;1R", b"\x1b[?1;1R"] {
            assert!(
                !read(&mut decoder, odd)
                    .iter()
                    .any(|event| matches!(event, Input::Cursor(..))),
                "{odd:?}"
            );
        }
        assert!(decoder.expects_cursor());
    }

    /// Whatever `bytes` put in the composer.
    fn typed(bytes: &[u8]) -> String {
        decode(bytes)
            .into_iter()
            .filter_map(|event| match event {
                Input::Text(character) => Some(character),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_terminal_talking_about_itself_never_reaches_the_composer() {
        // The three a terminal really volunteers: the foreground and background
        // reports it answers `OSC 10`/`OSC 11` with, and the clipboard an
        // `OSC 52` carries. Every one of them is a *string* -- so a decoder
        // that only knew `CSI` put `11;rgb:0000/0000/0000` into the draft, and
        // the clipboard of whoever pressed the wrong key with it.
        for report in [
            &b"\x1b]10;rgb:c7c7/c7c7/c7c7\x07"[..],
            &b"\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\"[..],
            &b"\x1b]52;c;aGVsbG8gd29ybGQ=\x07"[..],
        ] {
            assert_eq!(
                typed(report),
                "",
                "the body of {report:?} was typed into the composer"
            );
            assert_eq!(
                decode(report),
                vec![Input::Action(Action::Ignore)],
                "{report:?} was not accounted for as one sequence"
            );
        }
    }

    #[test]
    fn a_report_between_two_keystrokes_costs_neither_of_them() {
        // What a terminal really sends while a person is typing: the answer to
        // a query xfx asked, a cursor report behind it, and the keystroke that
        // was on its way. The first two are the terminal talking about itself
        // and the third is the user.
        assert_eq!(
            decode(b"a\x1b]11;rgb:0000/0000/0000\x1b\\\x1b[12;34Rb"),
            vec![
                Input::Text('a'),
                Input::Action(Action::Ignore),
                Input::Action(Action::Ignore),
                Input::Text('b'),
            ],
            "a report between two keystrokes ate one of them"
        );
    }

    #[test]
    fn an_osc_that_never_terminates_hands_the_next_keystroke_back() {
        // The `ESC` inside a string is either the first half of an `ST` or the
        // end of the conversation. When it is not followed by a backslash the
        // string is abandoned, and what that `ESC` then is depends on the byte
        // behind it: **decoded as an introducer only when that byte is neither
        // a C0 nor `DEL`** -- so the arrow key a terminal put on the wire
        // behind a malformed report is still an arrow key. A C0 or `DEL` is
        // grounded on its own instead, with no `ESC` handed back and therefore
        // no phantom Escape
        // (`a_truncated_report_does_not_invent_an_escape_key_in_front_of_a_control`).
        assert_eq!(
            decode(b"\x1b]11;rgb:0000\x1b[A"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Up)],
            "a malformed terminator swallowed the keystroke behind it"
        );
        // And a bare `ESC x` behind one is Alt-x: one unknown keystroke, not
        // the letter x in the draft.
        assert_eq!(typed(b"\x1b]52;c;AAAA\x1bx"), "");
    }

    #[test]
    fn a_control_byte_is_a_keystroke_however_long_a_report_has_been_open() {
        // The same rule `CSI` has (`Decoder::intruded`): an `OSC` string is
        // printable text, so a C0 in the middle of one is not part of it -- it
        // is the key the user pressed while the terminal was still talking, and
        // a Ctrl-C that cancelled nothing because a report had not been closed
        // is a turn the user could not stop.
        assert_eq!(
            decode(b"\x1b]52;c;AAAA\x03"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Cancel)],
            "Ctrl-C was eaten by an unterminated report"
        );
        assert_eq!(
            decode(b"\x1b]0;title\x7f"),
            vec![
                Input::Action(Action::Ignore),
                Input::Action(Action::Backspace)
            ],
            "Backspace was eaten by an unterminated report"
        );
    }

    #[test]
    fn a_report_that_never_ends_stops_eating_keystrokes() {
        // The bound `MOST_BYTES` puts on a `CSI`, sized for a string: a
        // terminal that opens an `OSC` and never closes it must not own the
        // keyboard for the rest of the session. The byte that overruns the
        // bound is the first keystroke again.
        let mut overlong = b"\x1b]".to_vec();
        overlong.extend(std::iter::repeat_n(b'A', MOST_STRING_BYTES));
        overlong.push(b'z');
        let out = decode(&overlong);
        assert_eq!(
            out.last(),
            Some(&Input::Text('z')),
            "the keystroke after an overlong report was eaten: {out:?}"
        );
        assert_eq!(
            typed(&overlong),
            "z",
            "the body of an overlong report reached the composer"
        );
    }

    #[test]
    fn the_bound_is_long_enough_for_the_reports_a_terminal_really_sends() {
        // A bound that cut a real `OSC 52` in half would turn containment into
        // a leak: the tail of the clipboard would be typed. Sized against the
        // longest string a terminal volunteers rather than against a `CSI`'s
        // handful of parameters.
        let mut clipboard = b"\x1b]52;c;".to_vec();
        clipboard.extend(std::iter::repeat_n(b'A', 2048));
        clipboard.push(0x07);
        assert_eq!(
            decode(&clipboard),
            vec![Input::Action(Action::Ignore)],
            "a clipboard report a terminal really sends was cut short"
        );
    }

    #[test]
    fn a_paste_still_owns_every_byte_between_its_markers() {
        // The one place an `OSC` is *not* a terminal talking: between the paste
        // markers every byte is content, so pasted text carrying `ESC ]` is
        // pasted bytes rather than a report that swallows the rest of the
        // paste.
        let out = decode(b"\x1b[200~\x1b]52;c;A\x07\x1b[201~");
        let pasted: Vec<u8> = out
            .iter()
            .filter_map(|event| match event {
                Input::PasteByte(byte) => Some(*byte),
                _ => None,
            })
            .collect();
        assert_eq!(
            pasted,
            b"\x1b]52;c;A\x07".to_vec(),
            "a report inside a paste was decoded instead of pasted"
        );
    }

    #[test]
    fn a_truncated_report_does_not_invent_an_escape_key_in_front_of_a_control() {
        // The `ESC` that ends a malformed string is the **terminal's**, not the
        // user's: it arrived inside a report xfx asked for. Handing the byte
        // after it to the bare-`ESC` decoder makes that decoder answer the
        // question it is built to answer -- "an `ESC` with a C0 behind it is the
        // Escape key and then that key" -- and the Escape it synthesizes is a
        // keystroke nobody made.
        //
        // Ctrl-C is the sharpest of them: the phantom arms the double-Escape
        // gesture and the real byte then cancels the turn, so one truncated
        // report leaves a session one keystroke away from throwing the draft
        // away.
        assert_eq!(
            decode(b"\x1b]52;c;AAAA\x1b\x03"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Cancel)],
            "a truncated report put an Escape nobody typed in front of Ctrl-C"
        );
        // And `DEL`, which the bare-`ESC` decoder reads as Alt-Backspace: here
        // there was no Alt, so it is the Backspace it is.
        assert_eq!(
            decode(b"\x1b]0;title\x1b\x7f"),
            vec![
                Input::Action(Action::Ignore),
                Input::Action(Action::Backspace)
            ],
            "a truncated report turned a Backspace into Alt-Backspace"
        );
    }

    #[test]
    fn a_truncated_report_ending_in_an_escape_is_one_escape_and_not_two() {
        // `OSC ... ESC ESC`: the first `ESC` ends the string, and the second is
        // whatever it is -- the Escape key, or the head of a sequence still
        // arriving. One of them, once. Two would be the double-Escape gesture
        // (`super::gesture`), and the gesture throws the whole draft away.
        let mut decoder = Decoder::new();
        let start = Instant::now();
        let mut out = Vec::new();
        for byte in b"\x1b]11;rgb:0000\x1b\x1b" {
            decoder.feed(*byte, start, &mut out);
        }
        assert_eq!(
            out,
            vec![Input::Action(Action::Ignore)],
            "the second escape was resolved before the timeout could say what it is"
        );
        decoder.flush(start + Decoder::ESC_TIMEOUT, &mut out);
        assert_eq!(
            out,
            vec![Input::Action(Action::Ignore), Input::Action(Action::Escape)],
            "a truncated report spent the user's double-Escape gesture for them"
        );
    }

    #[test]
    fn the_escape_a_truncated_report_hands_back_still_carries_a_sequence() {
        // The bound on the two cases above: only a **C0 or `DEL`** stops going
        // through the bare-`ESC` decoder. Everything a real escape sequence can
        // begin with still does, which is what keeps the arrow key behind a
        // truncated report an arrow key rather than a bare `[` in the composer.
        assert_eq!(
            decode(b"\x1b]11;rgb:0000\x1b[A"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Up)]
        );
        assert_eq!(
            decode(b"\x1b]11;rgb:0000\x1bOB"),
            vec![Input::Action(Action::Ignore), Input::Action(Action::Down)]
        );
        // And a printable byte is still Alt-something rather than text: a byte
        // out of a report the terminal truncated is not something the user
        // typed, so it does not reach the draft.
        assert_eq!(typed(b"\x1b]52;c;AAAA\x1bx"), "");
    }
}
