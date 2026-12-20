# xfx — TUI QA harness

Status: in-progress

## Active checks · 2026-12-21

[BUNDLE] At `ddc0b7c3` use `scripts/smoke.sh` for CLI and line-shell behavior and
`scripts/smoke-tui.sh` for terminal scenarios including fault injection. The paired sweep
checks the fx v0.0.20 archive and executable separately. The [inventory](tui-phase6/receipts/repin-v0.0.20/README.md)
observed 44 commands and seven key hints. Seven commands lacked a typed scenario.
Use isolated profiles, a private tmux socket and the guarded loopback fixture.
[TARGET] Run the changed surfaces and core set
on the same builds and geometry. Run the full set at each epic preview. Keep raw evidence
off-repo until scrubbed. For visual changes compare original and xfx captures side by side
with a per-gap checklist and a comparison sheet. Record coordinates for layout claims.
A registered scenario, a passing test, a matching frame and an installed build each answer
different questions. Report unmeasured paths explicitly.

## Historical harness specification · Phases 1–3, before v0.2.0

The registration and preview labels below apply to the cited builds. The runner and the
[program](07-fx-parity-program.md) determine current coverage and gates.

**Phase 1–3 implementation record.** `scripts/smoke.sh` still drives the line-oriented release
binary through a real pseudoterminal against a fake Gateway on loopback; `scripts/smoke-tui.sh` is
the second runner this document specified, and every Phase-1 and Phase-2 scenario below is
registered in it and runs against a release binary on a real terminal -- including the lettered row
3c, which is a Phase-1 restoration row driven by the `fault-injection` build beside it. Of Phase 3, the rows whose
ladder items have been built are registered too -- 22 for the edit history, 23 and 23b for the question
the model asks, 24 for the approval readiness gate, 25 for an amended approval, 26 and 26b for layout
convergence and 27 for the live theme re-tint. 26 and 26b are QA-only rows with no numbered item of
their own in that PRD's ladder; 27 is not -- it is the **report-only half** of item 23 in
[`03-tui-port.md`](03-tui-port.md), "Live theme monitor (mode 2031 / DSR `?996n`) with transcript
re-tint", whose own status there is partial and in the preview channel only. The remaining Phase-3 rows are
still specification, which they say where they are listed.

**Registered is not qualified, and neither is shipped.** A row being in the runner's two lists means
this repository's own harness drives it locally against a release binary it built -- nothing more. It
is not an independent confirmation of the claim behind it, and it is not a preview or published
build carrying that behaviour: rows 3d and 27 in particular are registered while the qualifications
printed with them (a terminal's own parser resync after a torn write; the unpublished mode-2031
monitor half) stay open.

**The scenario tables below are the specification; the runner is the registration.** Every id in
`scripts/smoke-tui.sh` begins with the row number it implements — `3b-shutdown-drain` is row 3b and
`20-alternate-screen-approval` is row 20 — and the runner reconciles its own two lists, the shell
array and the python `SCENARIOS` table, before it drives anything. So the one drift left for a
reader to check by hand is a row here that no id begins with; a runner with no row, and a row with
two runners, are both refused by the run itself.

## What this is, and what it is not

Two things in this epic are called "subagent", and they have nothing to do with each other:

- **fx's in-product subagents** — the `subagent` tool, the manager alt screen, the panel and its input
  routing. **Deferred**, in `docs/parity.md` and in `03-tui-port.md`, and this document does not change
  that.
- **This harness** — Claude agents driving the built `xfx` binary from outside, through a pty, and
  asserting on what the terminal received. It ships **nothing** into the binary: no flag, no
  entrypoint, no tool. It is test infrastructure under `scripts/` and `tests/`, and the honesty
  contract is unaffected because nothing is advertised.

The reason it has to exist: a TUI's contract is *what is on the screen*, and no unit test can see a
screen. Today's binary is testable by reading stdout because output is line-oriented; a cell grid
painted with minimal diffs is not, and "it looked right when I ran it" is not a receipt.

## The seed, and what it already proves

`scripts/smoke.sh` writes out two helpers under an evidence directory and runs them
(`scripts/smoke.sh:222-300`):

- `pty_shell.py` — `pty.fork()`, `os.execve` the real binary with an environment **built from nothing**
  rather than inherited (the comment records why: a developer with `XFX_PERMISSION_MODE=yolo` exported
  would otherwise be smoke-testing their shell instead of the binary), then a `select`-driven `pump()`
  that waits for a regex against everything captured so far, `send()` for input, and a `require()`
  that accumulates named problems instead of dying at the first one.
- `fake_gateway.py` — a loopback HTTP server that replays scripted SSE and records what it was sent.

It already asserts the shell prints a prompt, `/help` lists commands, `/model` reports the model, an
unknown slash command is refused, a **unicode** prompt is answered, and `/quit` exits — with the raw
transcript kept as evidence. Everything below is the same shape, with three additions: a **frame
oracle**, an **agent driver**, and **termios inspection**.

## Architecture

```
Claude agent (scenario author + judge)
   │  runs, reads captured frames, asserts, files the receipt
   ▼
harness runner (python)
   ├─ pty.fork() ──► xfx (release binary, real terminal)
   ├─ fixture server ──► fake gateway / fake llmux on loopback
   ├─ frame oracle: feed captured bytes to a VT emulator → cell grid snapshots
   └─ evidence dir: raw byte log, per-step grid snapshots, termios before/after
```

**Why an agent rather than a fixed script**: a scripted assertion can only check what its author
predicted. The failures a TUI actually has — a leaked SGR after a stream, a band that shrank and left
a stale row, a footer that repainted over the last line of an answer — are visible in a rendered grid
and invisible to a regex. An agent that can look at successive grids, compare them, and describe the
difference is the cheapest available oracle for "the screen is wrong in a way nobody wrote a test
for". Deterministic assertions stay in the runner; the agent adds exploration on top and, when it
finds something, its finding is **converted into a deterministic assertion** before the phase is
accepted. The agent is a discovery instrument, never the gate.

## The oracle

Three levels, cheapest first. Every scenario names which it uses.

1. **Byte assertions** (the seed's `pump`/`require`): a regex against the captured stream. Adequate for
   presence and ordering of escape sequences — "`?2026h` wrapped the frame", "`1049h` was never
   written", "the restore sequence contains no `1049l`".
2. **Cell-grid assertions** (new, the main oracle): feed the captured bytes to a VT emulator
   (`pyte` is the obvious choice) sized to the pty's own dimensions, and assert on **cell content**:
   the text of row N, that the footer's top row is where the geometry says it is, that a given cell's
   foreground attribute is what the theme says, that no row contains a stale fragment of the previous
   frame. Grids are snapshotted per step and written to the evidence directory as plain text, so a
   failure is diffable by a human and by an agent.
3. **Terminal-state assertions**: `termios` before launch and after exit, plus the **positive** raw-mode
   proof read from the child's terminal while it runs — the two-sided suite
   [`03-tui-port.md`](03-tui-port.md) §"Acceptance — terminal state, positively proven" specifies. This
   level is not optional in any phase, because it is the one property the product currently sells.

Snapshot discipline: a grid snapshot is committed as a golden **only** where the content is genuinely
deterministic (layout geometry, static chrome, a fixed fixture's rendered answer). Anything carrying a
clock, an elapsed time, a token count or an animation phase is asserted by predicate, not by golden —
otherwise the suite teaches people to re-bless it, and a re-blessed golden proves nothing.

## Fixtures and the mock-vs-live rule

All fixtures are SSE scripts served by the existing fakes (`tests/support/fake_gateway.rs`,
`fake_llmux.rs`, and smoke's python equivalents). Three rules:

1. **Every fixture's assistant text carries a unique marker string** — a token that exists nowhere in
   the product, in any real model's vocabulary, or in another fixture. The seed already does this
   informally (`shell answer`); the harness makes it a contract. An assertion is against the marker,
   so a screen that "looks right" but came from somewhere else fails.
2. **Mock-vs-live is decided by positive evidence, never by absence.** "No fixture marker appeared"
   is satisfied by a blank screen, a crashed binary, and a hung turn — it proves nothing. Each run
   therefore mints a **per-run nonce** and requires all three of:
   (i) the nonce is embedded in the prompt the scenario sends;
   (ii) the nonce is present in a **client-side capture of the request xfx actually sent** — not in a
   server-side log the harness also controls, and not a bare request id, which proves only that
   *something* was sent. In mock mode the fake servers already record method, path, headers and body
   and the harness asserts the nonce in that body. In live mode, where there is no cooperating server,
   the capture is xfx's own outbound record (a debug request log written under the evidence directory,
   or a loopback recording proxy the harness inserts) **or** a provable echo: the prompt instructs the
   model to repeat the nonce verbatim and the assertion is that it comes back in the rendered output.
   One of capture-or-echo is mandatory; a request id satisfies neither, because an id is generated
   whether or not the prompt reached anything;
   (iii) the rendered output is **non-empty** and contains the expected evidence — the fixture marker
   in mock mode, or a positively asserted live property in live mode (a real model id in the hint row,
   a generation id, a `usage` count greater than zero).
   Marker-absence may be used only as an *additional* negative check on top of (i)–(iii), never as the
   pass condition. This is the failure class where a mockup screen gets mistaken for real data, and it
   is only closed by requiring something to be present.
3. **Fixtures include the ugly cases**, because the pretty ones never fail: an SSE event split across
   several TCP writes; a stream closed mid-body with no terminator; a `finish` that never arrives; an
   `error` frame inside a 200; text containing CR, tabs, wide CJK glyphs, combining marks, ZWJ
   emoji, and an ANSI sequence the model emitted as *content* (which must be rendered inert, never
   obeyed). The Rust fakes already support the first two by construction.

The captured real stream `tests/support/llmux-live-minimal.sse` stays what it is — a regression
fixture of a daemon's actual bytes — and is one of the streaming scenarios.

## Scenarios by phase

Each scenario names its oracle level. Phases match [`03-tui-port.md`](03-tui-port.md) §"MVS ladder".

**Phase 1 — launch, restore, editor, streaming, approval.**

| # | Scenario | Oracle | Passes when |
|---|---|---|---|
| 1 | Launch and band ownership | 2 | The band floats directly under the document -- on a fresh session the welcome line and its blank row, then the composer on row 3, its blank rule row 4 and the hint row 5, with nothing painted below the hint (*restated for the floating band; this row used to say "painted at the bottom"*); prior shell output is pushed into scrollback, whole; `1049h` never written; frames wrapped in `?2026h`/`?2026l` |
| 2 | Cursor probe and scrollback push | 1+2 | CSI `6n` issued; pre-existing shell lines are still readable above the band after the first frame |
| 3 | Restore matrix | 3 | Every row of [`03-tui-port.md`](03-tui-port.md) §"Acceptance — terminal state, positively proven": normal, panic, SIGTERM/SIGHUP (assert `WIFSIGNALED`), TSTP/CONT (assert `WIFSTOPPED` while stopped), partial init, and no-SIGINT-handler. `termios` equality is asserted in every one, because only `tcsetattr` from the saved struct can produce it |
| 3b | Shutdown drain, no deadlock | 1+2 | Quit **while a fixture is mid-stream with the UI artificially slowed**, so the `UiEvent` channel is full and the async producer is pending in `send().await` on it: the process must still exit within the deadline, the terminal must be restored, and the session log's manifest must be published and self-consistent. This is the regression test for the drain protocol. Its second half drives a **genuinely full** non-blocking screen rather than an injected failure, and what it verifies is exactly two things: the starvation ends the session **bounded** -- exit 1, inside the deadline -- and the `termios` comes back. **It does not verify which road the session left by, and must not be read as doing so.** Whether a full screen refuses a whole vector or takes a prefix of one is the kernel buffer's business and varies by platform and by run, and the failure the session reports carries no route tag: `FrameFailures::failed` hands back the first error of the run and nothing about how many there were (`src/tui/event_loop.rs`), so neither the presence nor the absence of any particular wording in this row's capture is proof of a budget expiry. The two roads are proven where they can be proven deterministically instead: the budget's own semantics by `FrameFailures`' unit cases, and the partial road on a release binary by row 3c below. One Darwin trace of this row happened to show a prefix of 1,024 bytes; that is an observation of that run's kernel buffer, not a cross-platform capacity and not a claim this row asserts |
| 3c | A terminal that takes part of a frame | 1+2 | **Implemented** as `3c-partial-frame-containment`. The one failure a refusing screen cannot stand in for: every other restoration row fails a write that delivered **nothing**, so the terminal is where it was and the vector may be offered again, while here the terminal has really taken part of a synchronized frame. A `fault-injection` build's sink takes half of the first band frame onto the real pseudoterminal and then fails; the release build has neither the fault nor a way to ask for it. **The discriminator is split, and deliberately.** This session dies on the first band frame -- before a prompt can be typed and before a turn exists -- so the three-part nonce discriminator is driven in full against a **positive control**: the same fixture, geometry and profile with nothing injected, which renders this scenario's own marker and proves the setup really works. The torn session is then discriminated **against that control**: what the terminal took is asserted to be a real, incomplete **prefix of the very frame the control's launch paints**, the count the product reports is compared against the harness's own count of the bytes on the wire, exactly one frame is on the wire (the torn one was never offered again) and no frame was ever completed. **A cleanup-refusal fixture now makes this row's own cleanup segment fail too**, so the session ends fatally instead of restoring: the process leaves with its own error, but the restore this row used to assert going out cleanly, and the byte-identical `termios` that followed it, belong to the recovery path now tracked separately in row 3d below, not to 3c's exit. **The boundary this row does not cross**: what a terminal made of the incomplete prefix is still not something a fatal exit can show either way. This row proves **containment of the injected prefix itself** -- the torn frame is real, exact and never re-offered -- and, with its own cleanup now refused, claims nothing about restoration, parser recovery, or a restored screen. Nothing here passes by absence |
| 3d | Partial-frame-once: the primary band's recovery, raw bytes and post-cleanup state | 1+2 | **Implemented** as `3d-primary-band-recovery` (the `partial-frame-once` in this row's name is the injected fault it drives, not the runner's id for it), tracking the primary-band recovery path 3c's cleanup-refusal fixture no longer exercises. Against the same torn-prefix setup, this row asserts the recovery's exact bytes and their order in the same call as the partial: `CAN`+`BEL`, the OSC 8 close, the SGR reset, sync mode off, autowrap off, cursor shown, then a full rebuild of the owned band -- one attempt, and a failure of that cleanup or redraw is itself fatal. It then asserts the session state **after** that cleanup completes: raw prefix bytes, control sequences, exact cleanup order, and post-cleanup Grid, input, request, response, exit and `termios`. **What this row does not prove**: its Grid is sampled only after cleanup finishes, so it shows what the rebuild painted, not that the terminal's own parser actually resynced from the partial write -- that stays open here exactly as it stays open for row 3e's recovery, and every `Partial` outside the two recoverable repaints (a plane transition, a document append or carry, `/clear`, the theme query, the retint) remains fatal with no replay, unchanged by this row. 30 checks |
| 3e | A torn repaint of the alternate plane the session already owns: recovered once, fatal when its cleanup is refused | 1+2 | **Implemented** as `3e-alternate-repaint-recovery`. The other repaint whose whole intended content is in hand ([`03-tui-port.md`](03-tui-port.md) item 21's per-path table): a question about a change too big for the band is up on the plane it took, and one step of its walk (`C-n`) asks for a repaint of that plane -- no scroll, no plane transition, no native scrollback. Three sessions. A **positive control** on the release binary answers the same question end to end: the nonce is in the request it sent, the fixture's marker is on its screen, `1` lets the edit through, and `termios` is byte-identical. `partial-alternate-once` on the `fault-injection` build takes half of that first repaint and fails, then answers the fixed cleanup and the rebuild for real: the row asserts the prefix opens a frame after the question and completes none, carries no `?1049`, and is followed by the exact cleanup; that the rebuild **opens with exactly the bytes the terminal took and then finishes them** (the same rows, geometry and caret -- the discriminator a control cannot give here, since every trial's review screen shows its own workspace path); that a further whole repaint follows, the one the next tick owed; that the plane was taken once and not given back; that the rebuilt grid is on the alternate plane with the question and its choices and the user's own screen still saved behind it; that the answer is still taken -- `1` gives the plane back and lets the edit through -- with the nonce in the request, the marker rendered, exit 0, `termios` byte-identical and no give-up report. `partial-alternate` refuses the cleanup too: exit 1, no cleanup on the wire, one torn frame that never completes and is never re-offered, a reported accepted count equal to the bytes on the wire, `could not be recovered` on the terminal, the restore after the leave, `termios` byte-identical, the edit never run, and `last-tui-error.json` naming `partial`. Neither fault can land on the `1049h` that took the plane or the `1049l` that gives it back. **What this row does not prove**: every grid after the tear is rebuilt with the torn prefix and the cleanup cut out of the stream (the excised region is asserted to carry no `?1049` first), so it shows what the rebuild painted and nothing about what a terminal's parser did with the fragment. 61 checks |
| 4 | Raw mode positively entered | 3 | `ECHO`/`ICANON`/`IEXTEN`/`ISIG` clear, `VMIN=1`, `VTIME=0`, mouse tracking absent |
| 5 | Editor basics | 2 | Type, arrows, Home/End, word moves, Backspace/Delete; the composer grid matches the typed text; grapheme motion moves a ZWJ family as one unit |
| 6 | Soft wrap and growth cap | 2 | A long paragraph wraps word-aware, every row hung behind the composer's rail (`┃ `; *restated: this used to be "with hanging spaces" under a `> ` first row*); the composer stops growing at `content_bottom/2 + 1`, read off the band itself -- that many rail rows, the first `┃↑` once the draft's head scrolls out of the window -- rather than off a divider row |
| 7 | Multiline and paste **framing** | 1+2 | Shift/Alt+Enter and `\` continuation insert a newline. `?2004h` is enabled. A pasted block containing **embedded newlines, a `0x03`, and an ESC sequence** produces **exactly one** prompt: assert the fixture server received one request whose body carries the whole pasted text, that no turn was cancelled, and that the ESC was not decoded as a key. A paste over 1000 codepoints collapses to `[Pasted text #1, N lines]` on screen and expands verbatim on submit. Placeholder *atomicity* under cursor motion and delete is **Phase 2** ([`03-tui-port.md`](03-tui-port.md) §"Phase 1 and paste") and is not asserted here |
| 8 | Streaming render | 2 | The marker text arrives progressively across frames; final grid contains it exactly once; no SGR leaks past the answer (assert a plain-attribute cell after it) |
| 9 | Activity row | 2 | `• Thinking` with elapsed appears while the fixture withholds output, and the clock **freezes** while an approval is pending; the row's own literal foreground is asserted for **both** palettes (dark `38;5;252`, light `38;5;238`, matching upstream's `permission_auto_style` grey — `render.zig:55,86,105` — under xfx's own neutral name) and plain-attribute cells below it -- the blank row under it and the composer's cells after the rail -- prove no colour leaked past it (assert cell attributes, not a log line). *Restated for the fx activity row:* the row reads `• Thinking (Ns) (↑in ↓out)`, is found by the band reader as the row above the composer's blank row (no longer "row 21 above the divider"), and its token suffix is asserted in the dim grey (`245`) beside the label |
| 10b | Approval mid-turn does not deadlock | 1+2 | With a turn in flight and a submit already queued in `TurnWork`, answering the approval must still take effect — proving the answer travelled on `TurnControl` and not behind the queued prompt. A second submit while one is queued must be **rejected with a visible notice** and must leave the composer text intact |
| 10 | Approval panel | 2 | A mutating tool call in `ask` renders the 3-choice panel with the correct "always" wording; `1`/`2`/`3`, ↑↓, Esc and Ctrl-C each produce the right outcome; the fixture server sees the tool result that the choice implies |
| 11 | Ctrl-C as a byte | 1+3 | `0x03` cancels a running turn; a second exits 130; terminal restored in both |
| 12 | Theme detection | 1+2 | OSC 11 queried at start; a dark and a light fixture response each select the matching palette (assert cell attributes, not a log line) |

**Phase 2 — surfaces**, and the Phase-3 rows that are registered: the table is the registration's own
order, and a registered row listed under a phase that has not finished would be a row nothing runs.

| # | Scenario | Oracle | Passes when |
|---|---|---|---|
| 13 | Cell diff correctness | 2 | **Implemented** as `13-cell-diff-correctness`. After the diff replaced full-band repaint, the rendered grid is **identical** to the Phase-1 full-repaint grid for the same input — the diff is an optimization and must be observationally equivalent. The band is compared cell, colour and text attribute for attribute from its top row (found up from the hint; *restated: this used to start at the always-drawn divider*), and the document by content, the turn summary's elapsed seconds by predicate per the snapshot discipline above |
| 14 | No-op frame skip | 1 | **Implemented** as `14-no-op-frame-skip`. A tick with nothing pending emits zero bytes |
| 15 | Resize | 2 | **Implemented** as `15-resize-reflow`. SIGWINCH at several widths, including mid-stream; content reflows, no stale rows, band geometry recomputed -- a resize pins the floating band to the bottom of the new screen, and the rows the old band held are left blank (*restated: the band used to be asserted at literal rows on both screens*); a resize during an approval does not lose the pending decision |
| 16 | Slash menu | 2 | **Implemented** as `16-slash-menu`. `/` opens the picker in the rows a question would take -- the band's panel, **under** the composer between the rule that heads it and the bottom rule over the hint (*restated: this used to say "above the divider"*) -- with the composer still holding the caret; ranking is exact-prefix > alias > substring, ties in the order `/help` lists them. **`/exit` supplies the alias tier**: it is a real `SLASH_REGISTRY` alias for `/quit` rather than a test fixture, so `/e` -- which names no command -- must rank `/quit` above every command that merely contains an `e`, and the row must say which name put it there. A word that names nothing lists nothing. Esc dismisses without arming the composer's own double-Escape clear, and the dismissal survives further typing until the trigger kind changes; Tab completes, with a trailing space for the command that takes an argument (asserted through the caret, since a space is not a readable cell), and the completed command runs on one Return without reaching the fixture server The menu is read off the band's panel and not off every slash-shaped row on the screen, which the last reading proves against a document row in the menu's own shape (an answer line `  /help …` in the two-column indent). |
| 17 | Prompt history | 2 | **Implemented** as `17-history`. Two nonce prompts are submitted and a third line is typed and never sent. ↑ from the draft's first visual row recalls the newest submitted line and `C-p` reaches the one before it -- which is the whole point of there being two key families: the arrow is the composer's own row movement everywhere else in a multi-row draft, and `C-p`/`C-n` are the recall wherever the caret is. A further `C-p` at the oldest entry is refused rather than wrapped, asserted through the `C-n` after it because a refusal paints nothing. ↓ at the last visual row hands the captured draft back unchanged, which is the claim a recall that merely replaced the composer would fail. A recalled entry is then edited, and the next `C-p` starts at the newest entry again while the `C-n` after it returns the **edited** text -- the edit-resets-the-walk contract. Judged on the grid rather than on the wire: the composer row is extracted by `composer_text` from the rebuilt 24x80 grid at every step (`grid-02-history-draft` through `grid-09-history-edited-draft-returned`, written into the evidence directory), and the caret is asserted at the end of the recalled line, since a caret parked in front of it would make the edit an insertion into the middle. The two fixture markers are `run.marker(...)` values that appear in no prompt, so an echoed line can never satisfy a wait for one, and `len(fixture.bodies()) == 2` closes it: no recall sent anything. 17 checks. |
| 18 | `/setup` provider switching | 2 | **Implemented** as `18-provider-switch`. With a fake gateway **and** a fake llmux both up -- which is the whole design, because with one fixture running "the prompt went to the other provider" and "the prompt went nowhere" are the same observation -- `/setup llmux` switches, and the **next prompt reaches only the newly selected fixture** (each fixture has its own marker, and the one that was switched away from must record zero requests). The screen is not the evidence on its own: the profile is **read off disk** and must agree, carry the url of the daemon that was actually probed, and still hold the model chosen for the provider that was left. The scenario waits on the line the switch reports *after* its reload, so what it observes is the configuration that was re-read rather than what the write intended. Evidence: `switched`/`answered` grids plus `llmux-requests.jsonl`. |
| 19 | `/model` catalog and context meter | 2 | **Implemented** as `19-model-catalog-and-context-meter`. A bare `/model` reports the model and provider at once and hands the catalog load to the runtime thread; the rows arrive afterwards carrying the two columns a daemon publishes. **Both shapes are driven**: a model with a window and an effort list, and one with neither -- the second is what makes `context=unknown efforts=none` reachable, so the browser is shown to render an absence as an absence rather than only the happy case. The meter is the same claim twice: the catalog alone is a denominator with no numerator and the hint row must say **nothing** about context; one completed turn supplies `input_tokens` and the row then ends `· 12k/1000k 1%`, exactly one meter-shaped segment (*restated: upstream's statusline meter is `{used}k/{total}k {pct}%` with no `Context:` label, so "no meter" is the absence of that shape*). A layer that outranks the profile is reported by scenario 18's surface and by `tests/tui.rs`'s `the_catalog_browser_lists_context_and_effort_and_names_what_outranks_the_write`, which drives `XFX_MODEL` over a `/setup` write. Evidence: `before-any-turn`/`browsed`/`measured` grids. The **catalog-membership refusal** has its own real-pty receipt in `cargo test` rather than a scenario of its own, because what it turns on is the wire and not the screen: `tests/tui.rs`'s `a_model_the_daemons_catalog_does_not_publish_is_refused_and_the_next_turn_keeps_the_old_one` browses a fake daemon's catalog, types an id it does not publish, reads the refusal off the band, and then asserts the `model` field of the request the next turn actually sent. |
| 20 | Alt-screen approval | 2 | **Implemented** as `20-alternate-screen-approval`. A change whose before or after side is longer than the 160-byte summary takes the alternate buffer -- a property of the change, not of the terminal's height -- and the diff is asserted **only** on that plane while the primary plane's rows are asserted unchanged behind it. The answer gives the plane back, and every snapshot from the leave to the repaint carries the band's rows, so there is no intermediate blank grid. **Driven through both content mutations in one session**: an `edit_file` whose two strings outrun the summary, and a `write_file` that replaces the whole file -- whose "before" is the file that is there rather than a string the model sent, and which is the largest change this product makes. The second is not a repetition: the pair has to balance **per question** (entered twice, left twice), and the two halves discriminate each other because the edit's screen shows `alpha`/`beta` and the write's shows `beta`/`gamma`, so a screen carrying the wrong change fails on a named cell. Each half also asserts the file on disk is untouched while the question is up and is exactly what was approved afterwards. **A third turn drives the collision the escaping has to survive**: the file's own text with every line break spelled out as a backslash and an `n`. Those are two different files -- twenty lines against one -- and under an escaping that spent a backslash without escaping the backslash itself both sides rendered as the same string, so the screen showed the whole change as a no-op. What the scenario asserts is not that the two sides are different text but that they are different **shapes**: the side whose breaks are real gives each line a row of its own, and the side that only spells them is a wrapped run carrying the doubled literal, asserted on the rows under the `after` heading so the band's own summary of the same payload cannot satisfy it. Because the review is line-for-line, the far side of a twenty-line change is off the first screenful, so each half now also **walks** it with `C-n` to its clamped end and asserts the last lines there -- which is what the viewport exists for. A **fourth turn** drives a payload of 161 `ESC` bytes, delivered by the fixture rather than typed -- a raw control typed at a real terminal is an escape sequence to the input decoder rather than content, so driving it from the keyboard would measure the harness. Two claims the grid can make and a unit test cannot: the byte is **named by its code point** on the screen (`\u{001B}`, not one symbol standing in for every control), and the emulator finds no sequence it does not know, which is how "a hundred and sixty-one escape bytes reached the review and none of them reached the terminal" becomes a measurement. The pairwise claim -- that two *different* controls stay two different screens -- is proven in `cargo test` over the whole 65-scalar control domain at the permission boundary and pairwise at the renderer, because driving it here would cost two more approval turns to say less. The one-write invariant behind the restore is held by a counting writer seam in `cargo test`, because a sampled snapshot at a frame boundary cannot see a restore split in two |
| 21 | Paste placeholder atomicity | 2 | **Implemented** as `21-paste-entities`. Backspace at the placeholder's right edge removes the **whole** block -- the composer is empty afterwards rather than holding a damaged name -- and the block it removed is provably not on the wire; cursor motion steps over the summary as one unit, asserted through the **caret's own cell** as well as the row, because a caret left inside the name paints the same row; and recalling the line through history hands it back under a number this session has not used (`#3` after a `#1` a backspace took and a `#2` that was sent), with the **paste** on the wire rather than the words it looks like. A number a block was given is never given again, which is why the second paste is `#2`. The **undo boundary is a cargo receipt** here and a key in scenario 22: `tui::shell::tests::one_framed_paste_is_one_transaction_however_many_reads_it_arrived_in` asserts that one framed paste records exactly one `DeltaKind::Paste` entry whatever the bytes and however many reads they arrived in, that the keystroke after it is its own entry, and that two `C-_` presses take the keystroke and then the whole paste. `C-z` is still not undo on this surface, so no scenario drives one. Evidence: `collapsed`/`backspaced`/`stepped-over`/`answered`/`recalled` grids plus `gateway-requests.jsonl`. |
| 22 | Edit history and kill ring | 3 | **Implemented** as `22-edit-history`. `C-w` takes the last word and loads the **one** kill slot; `C-y` puts it back at the caret; `C-_` (`0x1f`) undoes the **yank** and the caret goes back with the text. **Redo is driven too, in both pinned spellings**: it has no control byte upstream (`shortcuts.zig`'s table has no arm for one), so Super+Shift+Z reaches a session as a CSI sequence, and a sequence is bytes -- `ESC[122;10u` and `ESC[27;10;122~` (`runtime.zig:3018,3025`) are written into the pty, which is exactly what a terminal speaking either protocol would write. Each spelling is proved on its own round trip -- redo, assert the composer text **and** the caret column off the emulator's own cursor, then undo again -- so neither rides on the other's work. What the scenario deliberately does **not** claim is that a given terminal emits those bytes for that chord: that is a claim about terminals, and only a receipt from one can make it. Four sequences are then proved inert with a keystroke behind them: the two near misses `ESC[122;1u` (no super bit) and `ESC[122;010u` (a spelling no terminal emits), driven while redo still holds something so that accepting either would show, and `C-z` (`0x1a`). A recorded edit then **clears** redo and the two real spellings stop meaning anything, proved the same way; and a submit is a **boundary** -- neither `C-_` nor either spelling puts the discarded draft back, and the session stays up. The caps, eviction and byte accounting stay in `src/tui/edit_history.rs`'s own cases, which is where a hundred entries can be counted. Evidence: `typed`/`killed`/`yanked`/`undone-yank`/`redone-csi-u`/`undone-after-csi-u`/`redone-csi-tilde`/`undone-after-csi-tilde`/`ctrl-z-and-near-misses-are-not-undo`/`redo-cleared-by-an-edit`/`undone-kill`/`submitted`/`after-the-boundary` grids plus `gateway-requests.jsonl`. |
| 23 | Question panel ordinals and freeform | 2 | **Implemented** as `23-question-panel`. A real `ask_user_question` call from the fixture puts **one** question of a two-question batch on the screen at a time, by ordinal, with the synthetic `Other` slot appended after the model's own options and the first option's description on its row; the title says which question of the batch it is. The batch is two questions rather than one because the result is an **ordered document** and a one-question batch passes whether or not order is kept. A model ordinal (`1`) submits at once; `3` at the freeform slot only **opens editing**, which is asserted through the terminal's own cursor on the draft row rather than through the `> ` marker -- the marker is painted whenever the slot is the marked choice and says nothing about where the next keystroke goes -- and the draft then takes `다시 묻지 마 — später`, whose caret column is checked against `unicode-width`'s measurement of it. The claim the screen cannot make on its own is made on the wire: the **next request's tool result**, correlated by call id on a `tool` message rather than by the tool's name (which is advertised in every request this suite captures), is `[{"question":…,"answer":"Thorough"},{"question":…,"answer":"다시 묻지 마 — später"}]` -- both answers, in question order, unclipped -- and exactly one request carries it. The panel is then gone from the grid the marker lands on. Evidence: `panel`/`second`/`freeform`/`answered` grids plus `question-requests.jsonl`. 21 checks. |
| 23b | Question cancelled, and a question interrupted | 1+2 | **Implemented** as `23b-question-cancelled`. **Escape declines the batch**: the panel comes down, the byte-exact `(user cancelled the question)` is what the next request carries as that call's result, once, and the turn carries on to the fixture's own marker. **Ctrl-C is a different key and a different claim** -- it stops the turn the batch belonged to -- so it is driven against a completion that asks **and then writes a file**, twice: once answered, where the write behind the question is observed to run and the turn asks for its own conclusion, and once interrupted, where the file never appears, the interrupted turn asks for **nothing more** (one captured request, and the fixture answers an unscripted one with a 500), and a **fresh prompt typed afterwards is answered** -- which is the positive half of "the turn stopped", since a requester still parked would fail there rather than at any absence. A file that never appears proves nothing about an interrupt unless the run that was not interrupted wrote it, which is what the answered half is for. Evidence: `cancelled`/`answered`/`interrupted` trials' grids plus their three request captures. 22 checks. |
| 24 | Readiness gate on an approval | 2 | **Implemented** as `24-approval-readiness`. An affirmative is answerable only after a frame that really disclosed *this* request was written and reconciled. **Positive control first**: the committed grid carries the title, the three answers and the always-scope *whole* -- including its tail, which is the half a fixed row allotment used to cut -- and `1` is then taken, evidenced by the answered call's tool result on the wire rather than by the panel disappearing. **Then the revocation**: a resize while the question is up drops the receipt, the same `1` is refused with `the question is not on the screen yet` on the screen, the file on disk is still the pre-edit content, and the question is left standing with its refusal visible; once the repaint for the new size has landed the same key lets the edit through and the file changes. Synchronized on the committed grid throughout, so no step is timed. **What it does not prove**: the pre-commit case, where a key is pressed strictly between the request arriving and its first frame -- there is no seam for it here and the tool call is asynchronous, so that boundary is proven by the deterministic `commit_band` cases in `cargo test --lib tui::event_loop` instead. Evidence: `disclosed`/`revoked` grids plus both trials' request captures. 9 checks. |

| 25 | An amended approval | 2 | **Implemented** as `25-amended-approval`. A decision the user amended, and where the sentence goes -- three claims no unit test can make together. **Trial A, allowed:** Tab opens the draft under `1. Yes`, asserted through the terminal's own cursor on the row beneath the answer rather than through the `> ` marker (the marker is painted whenever the choice is marked and says nothing about where a keystroke goes), the draft takes a phrase whose caret column is checked against `unicode-width`'s measurement, and the panel still shows all three answers and the whole always-scope beside it -- a draft is paid for out of what is left, never out of the disclosure. Enter then answers, and the file on disk holds the model's **own** `content` byte for byte: an amendment is context, never an argument. The wire carries the rest: the first request bearing that call's result also bears the phrase as a `user` message, exactly once, **after** the result (ordered by walking the request's parts, because upstream merges consecutive user messages and hoists results to the front of the merged one), and the phrase is **not** inside the result's own `output` -- a sentence merged into the tool's report would read as the tool's own account of what it did. **Trial B, refused:** the marker walks to `3. No`, Tab opens *that* side's draft, and a second phrase is submitted with Enter; the target does not exist, the result the model is shown says the call was not permitted, and the second phrase follows it under the same ordering. Both submitted phrases are then asserted **on the answered/denied grid**, not only on the draft grid: the sentence is read back in the transcript on a `[you]` row when the runtime reports the delivery, so what the user sees and what the model was told cannot disagree. **Trial C, interrupted:** a filled draft plus Ctrl-C, then a fresh prompt -- and the phrase typed at the interrupted panel appears in no captured request **and on no grid after the panel came down**, though it was on the screen before it (`grid-01-filled`), which is what makes the absence an observation rather than a phrase that was never rendered. That is the leak test at release level, on all three copies. The three phrases are distinct and appear nowhere else in the harness, so a grep across the evidence directory separates "the sentence reached the wire" from "the sentence was echoed on the screen": the two submitted ones are in a request capture *and* on a grid, the interrupted one is only ever on a grid. `termios` is asserted raw while a draft has the keys and byte-identical to `before` after each session exits 0. Evidence: `draft`/`answered`/`deny-draft`/`refused`/`filled`/`after-interrupt` grids plus the three request captures. 39 checks. |

| 26 | Layout convergence: document and draft survive growth/undo, and the band's steadiness survives a panel opening and closing | 2+3 | **Implemented** as `26-layout-stabilization`. Three ordered document lines are answered, then a paste grows the draft to three rows and an undo (`C-_`) shrinks it back to one -- both read off combined screen+scrollback (`Grid.document_text()`), so a line the growth or shrink carried into scrollback is not missed -- before a separate turn opens a real inline approval panel (`edit_file`, denied), whose own growth and close are asserted not to disturb the earlier lines either. *Restated for the floating band:* the band geometry is read relative to where the band is found rather than at literal rows 21/22 -- the paste grows the band **downward** from the composer's unmoved first row and the undo puts the rule and the hint back with nothing painted below; the panel opens between the rule under the composer and the bottom rule, with the activity row above the composer and the band's top directly under the document's last row, and closing it gives the rows back. All four markers -- the three document lines and the turn's own -- survive once each, in order, across the whole session. The session then clears its draft, and a timed idle watch confirms the screen writes nothing for the settle window before `C-D` and a byte-identical `termios`. 37 checks. |
| 26b | Layout convergence under a held reply: the composer really yields rows to a panel | 2+3 | **Implemented** as `26b-composer-yield-to-panel`. An `edit_file` call's reply is held behind a `release_when` gate while the request is confirmed captured and still unanswered -- an active turn, not a settled one -- and a ten-row draft is pasted and read off the committed grid during that hold, so the panel's later growth is read against a composer the harness knows was already tall rather than one raced into being tall. Releasing the reply opens the real panel: the composer's visible rows drop from ten to five -- the first `┃↑` -- with the draft's own tail shown unedited, and the activity row, the yielded composer, the panel between its two rules and the hint are located on the grid by the band reader and asserted at the rows this fixture's own budget puts them (*restated: the panel used to open above a divider and leave six composer rows; it now sits under the composer and the activity row's blank padding is dropped on a screen this full*). All three choices and the always-scope tail are asserted; a deny then restores the full ten-row draft unedited, and `termios` is asserted before and after. 25 checks. |
| 27 | A background report re-tints what is already on the screen, and changes nothing else | 2 | **Implemented** as `27-live-theme-retint`. The trial's palette is decided by the launch's own `OSC 11` conversation rather than by `XFX_THEME`, and dark is also the fallback, so this row does **not** read its dark start as proof the reply was adopted -- `12-theme-detection` owns that claim. The subscription is asserted positively (`ESC[?2031h` on the wire **before** any report is sent, so what is typed in next is a sequence a terminal only sends because it was asked to), and a draft is put in the composer first, so a report that reached the input decoder as text would land visibly. *Restated for the fx transcript:* the answer is plain now -- no palette colour of its own in either palette -- and what xfx paints into the document is its notice (`NOTICE`), each card's rail (`BODY`, the hint grey) and a turn's summary (`DIM`), the three roles the product's document re-tint moves. With the notice, both rails and the summary in the dark greys, the answer rows plain and the user's own words in the cards carrying **none** of xfx's colours, a light background report must move the notice, the rails and the summary to the light greys, leave the answer rows plain, leave the user's words unrepainted, leave **no** document row in the palette the session has left (the welcome line exempted by name: see the reported defect below) -- and change nothing else: identical row text, identical marker row/column, the caret back where the last frame left it, no new scrollback, the normal buffer, the draft intact, **zero** new provider requests, and no sequence the emulator does not know. A second report returns it, asserting the dark greys back, nothing left in the light palette, and text and caret as they started; the session then exits 0 and gives the subscription back with the rest of the terminal (`RESTORE` in the settled text). **The `XFX_THEME=dark` session is a control, not a mutation proof**: it sends no background query at all, and the same report plus a `z` in **one** write leaves its palette, its document rows and the band's own colours untouched while the `z` reaches the composer -- which is what makes "nothing changed" bounded rather than a sleep, since the decoder consumes one read in order. It cannot stand in for a build without the re-tint. A third trial reports mid-stream: head and tail arrive in one `text-delta` the fixture then holds open (in paragraphs, since a line shows only once the presenter has its end), so what is already on the screen -- the card's rail -- is re-tinted while the tail is still inside the product; the head and the tail released afterwards are both plain, once, with the run's own nonce on the wire, and xfx's own line written after the report (the interrupt notice) is in the light notice grey, the palette now in force (*restated: the head and tail used to be asserted in the body greys, which prose no longer carries*); the streaming session leaves with 130. **Reported defect, exempted by name:** the welcome line's brand and version are in xfx's own `BODY`/`DIM` greys but the re-tint vector never addresses that row on this branch's release binary, though `e153ff3` says a report recolours "the welcome version"; the exemption is to be deleted when the product recolours it. **Which of the product's own buffers held the tail is not readable from a screen** -- `src/tui/pacer.rs`'s unit tests own that -- and offscreen native scrollback is not repainted by any of this. 57 checks. |

**Phase 3 — depth.** Undo/redo and kill-ring behavior (2, row 22), question panel ordinals and
freeform (2, rows 23 and 23b), the readiness gate (2, row 24), an amended approval (2, row 25) and
layout convergence (2+3, rows 26 and 26b) are implemented and registered above. Rows 26/26b are a
release-binary receipt: ordered markers survive across combined screen+scrollback through a real
panel's growth/close (26), and a held-reply composer really yields rows to that panel and gets them
back (26b). Row 27 is registered on the same footing for the report-only half of the live theme
switch, with the monitor half it sits on still unpublished (see the paragraph below). The exact-same-instant idle-replay proof -- zero bytes, unchanged geometry after every
transition -- is a separate in-crate test,
`document_and_band_transitions_settle_without_reemitting_document_rows` in `src/tui/event_loop.rs`,
not something either PTY row drives, and neither substitutes for the other
([`03-tui-port.md`](03-tui-port.md) item 22). Commit self-check **recovery** under an injected
partial write (1+2) is no longer wholly planned: the containment half of that row is driven by 3c
above, 3d drives the primary band's recovery and 3e the recovery of a repaint of the alternate plane
the session already owns -- the two repaints whose whole intended content is in hand -- in the
preview channel only; the primary band's is independently confirmed on the direct-launch tmux arm
(see the paragraphs below) and on herdr, the alternate plane's on herdr. Every other `Partial` is contained
and ends the session with the diagnostic (the per-path table below).
Live theme switch re-tints the transcript (2) is registered as row 27 above, for the report-only half
only: the report arrives because the harness types it, and the monitor that would let a terminal
volunteer one is in the preview channel only; scenario 27 drives it on release binaries, and no
independent emulator run has sent a live theme change.

**Theme monitor status, beside the row above.** The mode-2031 monitor half itself (paired
enable/restore; a SIGCONT arms an outbound `?996n` query delivered on a checked counted paint tick,
and the `997;n` reply is decoded before focus and consumed on input) is in the preview
channel only -- see item 23 in [`03-tui-port.md`](03-tui-port.md). What **is** tracked in the table
above is row 27, and only the report half of the feature: its 57 checks cover the visible-band
completed notice/rail/summary roundtrip with the answer left plain, the uncoloured card text, and the draft/caret/history invariants --
full detail is asserted only dark-to-light, with the light-to-dark return asserting
text/caret/history/colors -- plus the locked-report-and-z fence and a pending-stream tail completing
in the new color. Two limits
stay qualified rather than closed: offscreen native scrollback is not repainted, and the
pending-buffer's internal location is proven only by unit test, not against a real screen. What has
**no** row here is the monitor half itself -- the paired enable/restore across a suspend, the SIGCONT
`?996n` query and the `997;n` reply -- and no row here drives a report a terminal sent of its own
accord: every report in row 27 is one the harness typed. So that table's count (34 scenarios, oracle
925/0, row 27 among them) is this suite's own local regression green and is not a qualification of
the theme monitor, nor a claim that any published build carries it.

**The self-check's first half is in the preview channel, and it is deliberately not a scenario
here.** The per-vector output preflight of item 21 in [`03-tui-port.md`](03-tui-port.md) refuses a
vector *before* it is written, and what proves it is `src/tui/check.rs`'s own cases plus the tamper
cases in `src/tui/frame.rs` and `src/tui/term.rs`, where a real emitter's bytes are altered at a
`#[cfg(test)]` seam and the refusal is observed before a fake writer sees them. That seam exists for
in-crate tests only and is in no binary — including the release binary this harness drives, which is
why the claim cannot be restated as a scenario here. The scenarios above must not be read as covering it. They are a
**positive** regression: the screens a correct emitter leaves, on a real terminal. A mutation test
beside them mutates the **emitter**, which is a different question from what the terminal did with
the bytes — so neither of the two is an injected partial write, and neither closes this row.
**An injected partial write is now driven, and between 3c, 3d and 3e it closes the containment half
of the row and drives recovery for the two repaints whose content is in hand; what it leaves is the parser-resync
claim, which no measurement here can make.** Scenario 3c above puts a real prefix of a real frame on a real terminal and asserts what this
product does about the prefix itself: the vector is never offered again and no frame was ever
completed. With its cleanup segment now refused by fixture, 3c's own exit is fatal and asserts
nothing further. Scenario 3d then drives the primary band's recovery -- the exact `CAN`+`BEL`, OSC 8
close, SGR reset, sync/autowrap off, cursor shown and owned-band rebuild, in the same call as the
partial -- and asserts the session state after that cleanup: Grid, input, request, response, exit
and `termios`. Scenario 3e drives the same cleanup and a whole repaint of the alternate plane a
question already owns, and its containing pair. What none of the three asserts — because no
measurement here can — is that the terminal's own parser recovered: their grids are built only from
what follows the cleanup (3e's with the prefix and the cleanup cut out), so they show what the
rebuild painted, not a resync proven from the terminal's side. Path by path, with the reasons item 21
in [`03-tui-port.md`](03-tui-port.md) gives in full:

| Write | On a `Partial` | Driven by |
|---|---|---|
| The primary band's frame | recovered in the same call; the whole frame is in hand and nothing enters native scrollback | 3d (release binary); 3c with the cleanup refused; `src/tui/event_loop.rs` and `src/tui/frame.rs` cases |
| A repaint of the alternate plane the session already owns | recovered in the same call; no scroll, no plane transition, no native scrollback, and the surface shares its screen with nothing | 3e (release binary, both faults); `tests/tui.rs`'s `fault-injection` PTY cases; `src/tui/event_loop.rs`, `src/tui/frame.rs` and `src/tui/check.rs` cases |
| A plane transition (the `1049h` that takes the plane, the `1049l` that gives it back) | contained, fatal: after a torn `1049` which buffer the terminal shows is unknown | `src/tui/event_loop.rs`'s `a_torn_frame_that_takes_the_plane_…` and `a_torn_frame_that_gives_the_plane_back_…`; no fault in the release-binary harness arms on either |
| A document append or carry | contained, fatal: a row already in native scrollback cannot be taken back, and upstream gives up the same way | `src/tui/event_loop.rs`'s `a_partial_append_…`; a carry takes the same road (`disposed`) and has no case of its own |
| `/clear` | contained, fatal: an erased scrollback is irreversible | `src/tui/event_loop.rs`'s `a_partial_clear_…` |
| The theme query | contained, fatal: not a repaint -- a prefix never completed the query and it moves no cell, so there is nothing to rebuild, only a re-ask | `src/tui/event_loop.rs`'s `a_partial_theme_query_…` |
| The retint of the visible document rows | contained, fatal: its cells are in hand but its rows can hold what the terminal had before xfx ran, which the shadow does not, so only a cell replay could recover it and none is attempted | `src/tui/event_loop.rs`'s `a_recolour_the_terminal_took_part_of_…` |

Each contained `Partial` is exactly as unreadable and un-replayed as before, and ends the session
with the diagnostic below.

**Independent real-terminal confirmation, 2026-10-06.** An external subagent drove frozen release
binaries on the direct-launch tmux arm and compared every `termios` word exactly, with nothing
masked: the control exited 0; partial-frame-once exited 0 -- a torn 248-byte prefix, the fixed
cleanup, a complete rebuilt frame, and input working afterwards; partial-frame and frame-refusal
each exited 1; all four left `termios` byte-identical. Frame-refusal left `last-tui-error.json` as
`{"schema":1,"reason":"exhausted","error_kind":"Uncategorized","errno":5}` and partial-frame as
`{"schema":1,"reason":"partial","error_kind":"Other","errno":null}`. An earlier run in a tmux pane
with an interactive shell read the kernel-state bit `PENDIN` (`0x20000000`) as 1 before and 0 after.
That is recorded as an environment observation: a non-xfx reference program that makes the identical
restore call and writes the same mode/restore escape bytes reproduces it, the process's own readback
right after the restore shows `PENDIN`=1, and under herdr the same xfx run left every `termios` word,
`PENDIN` included, exactly equal. The same independent agent then drove `72cdea8` release binaries on herdr, typed into an
interactive shell with `PENDIN` already 1: control (u-form Ctrl-U cleared the draft, u-form
Ctrl-D on the empty draft exited 0), partial-frame-once (exit 0), partial-frame (exit 1),
frame-refusal (exit 1) and a double Escape (draft cleared, exit 0) -- every `termios` word,
`PENDIN` included, equal before and after in all five. With `7dbd1a0` binaries and this harness's own
fixture serving 3e's script on herdr's interactive arm, the same agent drove the alternate-plane
recovery: control and partial-alternate-once each exited 0 with the edit applied only after the
answer and the question still answerable after the walk step that tears it, partial-alternate exited 1
with the edit not applied and the `partial` record -- every `termios` word equal in all three. On herdr
the tear is observed on the screen only; 3e carries the byte-level proof.
None of this establishes the terminal's own parser resync.

**A diagnostic record exists beside this and does not move that boundary.** After the same
restoration attempt, a session `event_loop::disposed` ended on either road -- or that
`event_loop::recover_tear` ended because a recoverable repaint's recovery failed or was never tried
-- is written, independently of the torn screen, as a fixed four-field `last-tui-error.json`
(`src/tui/diagnostic.rs`; item 21 in [`03-tui-port.md`](03-tui-port.md)). It is proven by that
module's own cases and by native, `fault-injection`-gated PTY tests plus one unconditional positive
control in `tests/tui.rs` -- in-crate/native evidence. One row of the table above reads it: 3e's
containing trial requires the `partial` record a torn alternate repaint with a refused cleanup
leaves, and the session that recovered to leave none. That is one road of the record and not the
record, so this suite's 34-scenario/925-check green is not evidence for the rest of it (the
independent run above observed it on release binaries), and a tracked scenario for the rest is still
open if this row is ever revisited. It names which road a session left by; it is **containment's
record, not containment itself, and not the recovery 3d and 3e track**.

## Acceptance criteria per phase

A phase is accepted when **all** hold:

1. Every scenario for that phase and every earlier phase passes on a **release** binary, on macOS and
   Linux, on its own native runner.
2. The terminal-state suite (oracle 3) passes in every case, including the ones an earlier phase
   already had — restoration regressions are the class most likely to come back.
3. Every finding an agent made during exploration is either fixed or converted into a deterministic
   scenario above; an open finding with neither is a blocking item.
4. Evidence is complete: raw byte log, per-step grids, and `termios` captures, in a printed directory,
   for every scenario — the standard `scripts/smoke.sh` already sets.
5. Every run satisfies the three-part positive discriminator above — nonce in the prompt, nonce in a
   client-side request capture or provably echoed back, and non-empty output carrying the expected
   evidence — and
   every mock-mode assertion names its marker. A scenario that passes only because nothing appeared is
   a failed scenario.
6. `docs/parity.md` is updated in the same change for anything the phase made advertisable, and
   nothing the phase did **not** finish is advertised anywhere.

## Relationship to the existing gate

`scripts/smoke.sh` stays what it is and keeps running: it is the line-oriented product's receipt, and
that product does not stop existing when a TUI arrives — `xfx ask` is still a pipe-friendly command
with no terminal. The TUI harness is a **second** runner alongside it, gated on the same rule the
current one obeys: **no live credential, no network.** Both write evidence to a printed directory, and
CI runs both on native runners for the same reason nothing is cross-compiled — the tests that decide
whether a build is publishable open pseudoterminals and run child processes.
