# fx v0.0.20 reference update

Measured 2026-12-19 on macOS arm64 with tmux 3.7b, Bun 1.3.14, Python 3.15.2 and
the xfx debug binary built at `a6703d38`. The initial capture changes are at `09ba8ca8`.
The [archive and binary pins](../../../../UPSTREAM.md)
point to `1da8221cafc4df7893d5afd78ede6b93f1413837`. The cached download and the
executable inside it matched both hashes independently. The standalone executable
matched the archive member before and after the runs.

## Scope and results

The [per-scenario table](scenarios.tsv) covers 112 scenarios of 446.
[Totals and coverage](summary.json) retain the input hashes, failed and timed-out
pairs, per-run counts, changed-scenario subset, core subset and owner counts.
The 112 scenarios exercised 25.1% of the scenario set. **162 of 634
pairs matched (25.6%)**, with 14 identical and 148 normalized-identical.
472 remain unresolved, 0 failed and 0 timed out. No divergence
was approved for this pin. The other 334 scenarios (1,851 pairs) were unmeasured.

| Subset | Scenarios | Pairs | Matched | Unresolved |
|---|---:|---:|---:|---:|
| CI core | 10 | 51 | 38 | 13 |
| Migrated command and settings cases | 29 | 235 | 64 | 171 |
| All selected cases | 112 | 634 | 162 | 472 |

The main run used the [sweep](../../../../scripts/fxcap/sweep.py) at 40 rows by
120 columns, two workers and one `--only <scenario>` for each data row of
`scenarios.tsv`.
The `keys` run repeated six scenarios after preserving the old labels used by
CI's comparison and walking the final popup rows. Each row uses the last run of
that scenario, including every failure. The two run records overlap.
A pair can have several causes, and some rows still have no cause assigned.
The final ledger was reapplied with `--rescore` to the saved captures.
Run-specific paths, requests, auth screens, settings files, clipboard bytes and
trace contents stay outside the repository.

The inventory walk read **44 commands** in both menus and **7 key hints**. The
scenario corpus maps 37 of those commands and all seven hints by typed names and
key presses. That mapping alone cannot establish that an action succeeded.
`/launch`, `/close`, `/agents`, `/theme`, `/sandbox`, `/hook` and `/trust` have no
typed command scenario. Snapshot IDs from the preceding 444 scenarios are all
retained, including historical names for the renamed scopes and retired commands.
The set grew from 2,468 to 2,485 pairs. The last three commands of the
popup appear just before Down wraps to the first row. The final walk
captured all 44 command names.
All 54 scenarios selected by `ci-sweep.sh --select --base a6703d38` at
`09ba8ca8` are in the table. The 112 cases include all 44 scenarios identified
by MCP configuration in the [release study](../../research/delta-v0.0.20.md),
plus the seven file-picker candidates. Those seven did not establish the
missing-folder case, so `p6-at-missing` supplies a positive match and a miss.

## Frame checks

Each pair below links to a stacked comparison of the [tmux ANSI captures](frames/).
The cells were rendered at their recorded coordinates using `cells.py`, Menlo
and a STIX fallback for the banner, then composed by `parity-sheet.py`. The
images omit blank rows below the lower of the two last printed rows. The saved
ANSI files omit only trailing empty rows. Append blank lines to reach 40
line feeds to reproduce the full frames and verify the hashes in `summary.json`.
Coordinates are 1-based (row, column). An owner describes an unresolved difference and grants no exemption.

| Pair | Observed difference | Owner |
|---|---|---|
| [Provider](sheets/provider-carry.png) | fx lists Google at (14, 13). The second xfx provider is llmux at (15, 13). | D4 |
| [Retry, after Esc](sheets/p5-lifecycle-retry.png) | At (5, 1), fx says `Cancelled` and xfx still displays the HTTP 502 error. | T3-9 |
| [Missing folder](sheets/p6-at-missing.png) | At (5, 3), fx finds `src/store/slots.ts`. xfx reports that the directory is unavailable. | M2-6 |
| [Unconfirmed Ultrafast](sheets/fast-unconfirmed.png) | The notice starts at (8, 3) in fx and (7, 3) in xfx. The reply starts at (7, 3) and (9, 3), respectively. | M2-3 |
| [MCP startup](sheets/p5-mcp-menu-new.png) | The fx activity at (5, 1) counts one connecting server. The xfx footer already occupies (5, 1). | A4-4 |
| [Retired argument](sheets/settings-toggle.png) | At (5, 1), fx prints bare usage. xfx prints the former argument syntax. | M2-2, C5-3 |

## Failures reproduced and checks repeated

- The old parser refused the live popup with “a slash snap shows no menu”.
  The new parser uses the count from `/help` and requires identical command sets.
  Tests remove a row, replace a name without changing the count and contradict
  another help snapshot. Each case fails the read.
- The old `--resume-last` returned exit 2 and left an empty isolated home.
  Eighteen relaunch scenarios now send `--resume last`. Four allowlist scenarios
  exercise workspace and global scopes. Three alias and two setup scenarios
  exercise removal. Two settings scenarios cover the former control. The new
  core scenario saves Collapse tool calls, requires the exact fx refusal and
  checks the settings file stayed byte-identical on both products.
- An exploratory pass had five harness failures in the MCP and recovery waits.
  It also opened Google's method menu in place of the seeded Codex account.
  In the reverse switch, the former `FX_E2E_*` overrides did not direct the
  synthetic account to the fixture. An external connection attempt in that
  pass cannot be ruled out. No live credentials were supplied. The whole pass
  was discarded. The reported captures use a macOS sandbox denying outbound
  IP connections except localhost, `FX_AUTO_UPGRADE=0`, a fresh home, private
  tmux socket and explicit `FX_TEST_*` addresses. The negative probe failed
  with `EPERM` on 127.0.0.2 while the local gateway answered on 127.0.0.1.
- The fake gateway recorded Codex model and response requests on both switch
  directions, plan usage requests, a 404 on issuer discovery and 404s on update
  metadata. The missing-credential replay made no second Codex request.
  The recovery check finds `recovered on try 2` in the actual Ctrl+O view.
- The trace run yielded three JSONL files from fx and three Markdown files from
  xfx. Every JSONL line parsed. The comparison retained the extension, token
  counts, compaction percentages, model, retry counts and outcome. Tests skipped
  incomplete reports and rejected links, unsafe names, changed settings, a mismatched
  hash at each fetch stage and a replaced sound guard.
- Review regressions reproduced at `09ba8ca8` included a linked report
  directory, a batch that published its first report before rejecting a later
  link, an early sound check triggered by command echo, and five ordinary text
  rows whose clocks disappeared. The follow-up at `7f53c1e0` opens the directory once without
  following links, validates the full batch before publication, waits for the
  computed cue count and recognizes only transcript clock formats. All 88
  observed metadata clocks in the guarded run still matched. Repeating the
  trace case on the reviewed reader produced three valid JSONL files of
  37, 57 and 63 lines, and three Markdown files. This extra check does
  not add a pair to the comparison.
- At `09ba8ca8`, `test-capture.sh` passed all 156 tests. At the reviewed
  revision, the 11 focused capture tests and the forced slow-echo probe passed.
  `test-sweep.sh` passed 82 sweep tests and 28 CI tests. The preview checker
  caught 54 mutants and actionlint checked both sweep workflows. The train
  gate and hosted CI are separate checks.
