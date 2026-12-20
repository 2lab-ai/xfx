# SH-M2 integration checklist

M2-5 adds key and paste handling in the decoder and editors. Its
`src/tui/shell.rs` diff is limited to tests. History recall already keeps
the skill list closed. Keep the two shell cases named `m25_` green.

## Keyboard ownership

- In `Shell::route_read`, keep the `KeyReport` returned by `Decoder::feed`
  with **only the last event appended by that byte**. A bare Escape followed
  by a control can append two events. A rejected paste prefix can append
  several payload bytes. An unfinished key can append none. Keep the read's
  single clock and preserve batching, pending-frame holds and event order.
- Route reports, active questions, approval panels and approval review,
  transcript, sign-in and menus before the feature dispatch. Only dispatch
  shortcut commands and effort cycling in the editable composer. Emit the
  normal editor action once if no binding consumes the report. Never route
  a modal's ignored key as a command on the draft behind it.
- Handle `FeatureAction::CycleEffort` before any profile lookup. Use the
  selected model's declared effort levels in catalog order and wrap to
  the first level. Preserve the draft, cursor, selection and attachments.
  Keep the current turn's model unchanged. Update the footer and persist the
  next preference with no success notice. Retain the warning on save failure.
  `Shell::apply_effort` currently chooses between two kinds of notice and
  needs a silent-success path. Follow fx v0.0.20 `session_commands.zig` for
  the missing-level and loading-catalog notices.
- C5-3 should use the decoder's `Key` and `Chord` representation or move
  those types to its shared shortcut module. Reject all nine reserved
  bindings at configuration and dispatch. The decoder reports reserved
  chords because many have indispensable built-in actions. Keep the
  command allowlist closed and profile-only.

## Paste ownership

- At a start marker route earlier events in the read first. Bind the open
  frame to one surface and its identity at that point. Keep the existing
  question and amendment captures in their editors. `self.paste.capture`
  is the composer capture. A decision with no text field must consume and
  drop everything through its end marker. Never let a new decision, tab,
  question, field or approval choice inherit a previous frame.
- When the sign-in field is implemented, begin a separate `Capture` for
  `PasteOwner::AuthCode` or `AuthPicker` using that field's remaining
  byte limit. On each subsequent byte call
  `decoder.capture_byte(byte, now, &mut capture)` **before** `feed`.
  If true, that byte was consumed. If false, call `feed` on it normally,
  including on a possible continuation start. Avoid buffering secret
  payload as ordinary `Input::PasteByte` events. At settlement use
  `finish_secret(expected, |value| ...)` with the same live field identity.
  A device sign-in without an editable key field drops the frame.
  Use a wiping buffer for any owned copy and clear raw read storage.
  On cancellation, focus change, shutdown or failed validation reset the
  capture. Keep discarding remaining frame bytes through the end marker.
- At the terminal-drained branch in `event_loop::burst`, use the clock
  from the readiness check in `Shell::end_delivery_at`. Only with the same
  active composer or sign-in field call
  `decoder.expire_paste(now, &mut capture)`. A true result discarded the
  whole stalled frame. Emit no PasteEnd, insert nothing, spend no block ID
  and skip any empty-paste clipboard fallback. Keep processing the normal
  delivery result for any owed warning. A partial adjacent start marker
  is handled inside `end_delivery` for all owners. Preserve its discard
  state until a mismatched prefix or a completed frame and a fresh quiet.
  Do not expire at the read cap, on a pending read or over a decision.

## Integration test cases

| Input | Assertion |
|---|---|
| Raw Ctrl-T, CSI 116;5u, CSI 27;5;116~ on an existing draft | One catalog step apiece, wrap, unchanged draft, silent successful persistence, correct next turn |
| Same bytes at a question, approval or picker and Kitty key release | No preference write, answer, command or replay into the draft |
| Escape and Ctrl-T in one read, typed t, raw Ctrl-C and Ctrl-D | Escape has no chord, typed t inserts, built-in interrupt and exit remain reachable |
| Raw PTY CSI 127;5u and CSI 27;5;127~ after `keep foo.don't` | `keep foo.` remains. Ctrl-W instead leaves `keep ` |
| Incomplete paste after `keep`, 999 ms then 1000 ms after its last byte | Still framed just before expiry, then `keep` unchanged. Next typed character is an edit |
| Same stall with approval or question active followed by 1 and Enter | No answer and no control message, even after expiry would have fired for a composer |
| Composer paste interrupted by a new approval and a delayed marker | Neither an approval nor text in the new prompt. Subsequent paste starts clean |
| Adjacent blocks with an end/start boundary split at each byte | One paste and one undo. An intervening byte drops the suffix and any Enter in it |
| Invalid UTF-8, over-limit data, a new sign-in, cancellation, and a device-only picker | No partial value, stale transfer, clipboard read, shortcut or raw secret event |
| Recall a prompt ending in `$dem`, wait for skills refresh, restore the draft, then type the mention normally | No list on recall or refresh. Typing still opens it |
