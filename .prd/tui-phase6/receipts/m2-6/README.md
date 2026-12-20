# File completion on fx v0.0.20

Measured 2026-12-21 with xfx `5ec4b4a9b` on `d1c3fb8c9`, macOS arm64,
Rust 1.100.1. [Source fingerprints](source.sha256) are relative to `src/tui`.
This replaces the partial report in #114. That merge contained only a
file-index change. Its four claimed regression cases were absent from the
merged patch and are not counted here.

## Paired checks

The guarded capture harness used 40 rows and 120 columns, isolated profiles,
a private tmux socket and a loopback fixture. Both binaries ran the same keys.
The reference executable SHA-256 was
`76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c`.
The xfx capture build SHA-256 was
`e45119216562c97e01b84f6f9e217b2ae5ef8bac70c64569edf982d5b6864f55`.

| Input | Observation in both panes, rows counted from 1 |
|---|---|
| [Missing relative parent](fallback.png) | `@store/slots` found `src/store/slots.ts` on row 5. |
| [Recent mentions](recent-list.png) | Initial `@` showed AGENTS.md and CLAUDE.md on rows 5 and 6. After submitting the prompt, rows 11–14 were src/views.rs, quoted file.md, AGENTS.md, CLAUDE.md. Enter inserted `@src/views.rs` on row 9. |
| [Literal tilde, Enter](file.png) | Row 5 of the results showed `~/store/slots.ts` under the workspace. Enter put `@./~/store/slots.ts` on row 3. |
| [Literal tilde, Tab](folder.png) | Row 3 kept the `./` prefix. Rows 5 and 6 showed the workspace directory and its child. |
| [Direct listing](anchored.png) | `@./store/slots` kept the directory error on row 5. A failed index search uses the file error. The source of the lookup controls both the error and completion. |

The three recent-mention frames and four tilde frames matched after excluding
the product banner, in both text and attributed terminal output. They are
separate from the sweep. The [literal](literal.cap) and [recent](recent.cap)
files reproduce them using `FXCAP_SCENARIOS` set to the following temporary
directory. No real workspace contents are needed.

```sh
r=.prd/tui-phase6/receipts/m2-6
fixture=$(mktemp -d)
cp "$r"/literal.cap "$r"/recent.cap "$r"/recent.json "$fixture/"
mkdir -p "$fixture/literal-ws/~/store/records" "$fixture/recent-ws/src"
for file in literal-ws/~/store/slots.ts literal-ws/~/store/records/row.txt \
  recent-ws/AGENTS.md recent-ws/CLAUDE.md recent-ws/apple.txt \
  'recent-ws/quoted file.md' recent-ws/src/model.rs recent-ws/src/views.rs
do
  printf 'fixture\n' > "$fixture/$file"
done
export FXCAP_SCENARIOS="$fixture" FX_AUTO_UPGRADE=0
for scenario in literal recent; do
  for binary in fx xfx; do
    scripts/fxcap/capture.sh "$binary" "$scenario" 40x120 "$fixture/$binary-$scenario"
  done
done
```

Run with `FX_BIN` and `XFX_BIN` pointing to verified executables.
The sweep ran all ten `ci-core.txt` cases and four picker cases
(`filepicker`, `p5-at-rank`, `p5-input-at-folders`, `p6-at-missing`).
All 33 picker pairs matched after normalization. The core matched 39 of 51.
The other 12 were resize (2), model (4), quit (1), settings (2), statusline
(2) and streaming (1). Total 72/84, no failed scenario or timeout and no
approved divergence. Other scenarios were not measured in this run.

## Regressions and cost

- A directory listing stays authoritative for existing, anchored or denied
  parents. Missing relative parents fall back to the current scope only.
  A stale walk cannot return a previous scope's entries.
- Before the completion fix, Enter changed a workspace `~` to a home reference.
  The previous implementation also promoted folder creation, and a repeated
  edit followed by undo left the wrong file first. The tests reproduced all three.
- The picker interleaves mentions and successful file edits. Only indexed
  paths can be promoted. A deferred undo carries the remaining ordered paths,
  without content. Resumed hints are independent of the live undo history.
  A queued tool row used to put the undone path back after the display caught
  up. The failing test now passes because runtime events update the order
  before display pacing.
- The cap counts 100,000 files, excluding directories. With 100,000
  accented/CJK paths, 72 complete queries agreed with exhaustive scoring.
  Median 0.389 ms, p95 5.135 ms, maximum 5.265 ms. This corpus does not
  establish a 2 ms p95 per keystroke. The separate mixed-path cost gate
  measured 1,460 keystrokes at 0.295 ms median and 1.727 ms p95 (8 ms limit).
- 121 focused tests passed. The full default run passed 6,169 with 8
  ignored. The fault-injection library and TUI passed 5,438 with 7 ignored.
  Formatting, both Clippy builds, preview checks, environment checks
  (144 fixtures and 52 probes), CLI smoke (47) and TUI smoke (1,167) passed.
  The local release build warned that debug-info stripping could not load
  LLVM. The runnable binary above is the one measured.
