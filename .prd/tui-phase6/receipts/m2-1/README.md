# M2-1 — shared fuzzy matching and model order

Measured 2026-12-19 on macOS arm64 with Rust 1.99.1, Bun 1.3.14 and tmux 3.7b.
The tested code is `b646878c` on base `a6703d38`. Both xfx candidate builds
predate the code commit, so their banners show the base. The build digests
below distinguish them.

## What changed

The menu and inline column already called `model_search::ranked`. They now
score the full ID and the name after the last slash, with the higher tier
first, lower field index next and catalog order for ties. For a name, an
exact hit beats a prefix, which beats a substring. A query of at most 64
characters can also match by words or by letters in order. Descriptions
support literal matches only. The shared filter keeps base order and drops
word and fuzzy hits when a literal hit exists. See `src/tui/fuzzy_match.rs`
for R1 through R12 and its tests for the upstream examples.

This unit leaves the slash popup to M2-2, the model frame to M2-3 and the
submitted-command resolver unchanged. The pure matcher ranks `/model` as the
sole primary name for `/mdl` in xfx's command registry.

## Observations and open differences

All runs used a private tmux socket and HOME, a fake credential, a loopback
gateway, sound and browser guards, and `FX_AUTO_UPGRADE=0`. The JSON files
hold the unmodified 40×120 ANSI pane snapshots keyed by the scenario's snap
labels. These are the cells emitted by tmux. The sheets show rows 1–20 with
equal 120-cell widths, rendered using Phase 5's `usage-screen/render.py`
and the `using-dotprd` comparison script. Menlo lacks the stylized banner
glyph. The JSON retains it.

| Scenario | Captures | What was checked |
| --- | --- | --- |
| `m2-1` | [fx](fx.json) and [initial xfx](initial.json), 12 pairs | Eight-model reference run before the byte-mask optimization. All nine nonempty lists agree on model IDs, ordering, color, horizontal position and selection. Both reject the 67-character query, and Enter chooses `openai/gpt-4o`. |
| `m2-1-ranking` | [control](base.json) and [optimized xfx](xfx.json), 15 pairs | Nine models including `acme/a-gpt-4o`. The control ranks this substring first in both lists and Enter chooses it. The candidate ranks and selects `openai/gpt-4o`. The candidate still finds Sonnet at 64 characters and returns an empty list at 67. The control still finds Sonnet at 67. |

- [Model menu](paired-menu.png) shows the reference and initial xfx
  selection on row 7. The header text and color, note indentation and
  footer height differ. At zero rows fx says `no matching models.` and
  xfx says `No models found.`. The selection notice uses `global` on fx,
  `user` on xfx. Its wrapping starts the inline suggestions on row 10 on
  fx and row 9 on xfx.
- [Slash input](paired-slash.png) shows `/model` on fx row 7 and no popup
  on xfx. The old `picker.rs::rank` stops at a substring. This integration
  remains open for M2-2 and SH-M1.
- [Ranking change](ranking-change.png) shows the control and candidate.
  The control was `96b28ff5`, whose tree differs from `a6703d38` only in
  `.github/preview-epoch`. Two standalone checks on the base's model search
  also failed for basename priority and a repeated query past the limit.
- The initial harness still used the older `FX_E2E_GATEWAY_MODELS_URL`
  spelling. The loopback server received the models GET and returned HTTP
  200 on both runs. No provider or usage command ran. The [expanded reference](fx-ranking.json)
  and [optimized xfx](xfx.json) ran again using REPIN's isolated
  `FX_TEST_*` endpoints. The fake gateway returned HTTP 200 on each models
  GET and the pinned executable digest stayed unchanged. All 15 xfx frames
  repeated byte for byte.
- [Final comparison](paired-ranking.png) shows the optimized result on
  the nine-model catalog. Across 15 pairs, all 11 nonempty listings agree
  on ID order, horizontal position and visible cell attributes. Both empty
  searches and the model choice agree. The slash popup gap and the layout
  differences above remain. No full screens are identical.

| Binary | SHA-256 |
| --- | --- |
| fx v0.0.20 | `76a259490ded4102280618a0b710cfc16224197c29ca22c68afc24f070a8201c` |
| initial xfx | `8ea92116225c933f96e7db649a84f103ae9fc218410b8b4c8b920c9ce58db7a8` |
| control xfx | `7aa162cc66424f5d93a64512e646bb549853d2460bed21aa5680e3a98a310f27` |
| optimized xfx | `2b3f646294213e65171895c4a38bf5222e1894f75376f52bfa5ef650db67b40a` |

## Reproduce

From the repository root, with a local upstream checkout at `$FX_SOURCE`
containing `1da8221cafc4df7893d5afd78ede6b93f1413837`:

```sh
R=.prd/tui-phase6/receipts/m2-1
python3 -I "$R/compare.py"
python3 -I "$R/oracle.py" "$FX_SOURCE"
cargo test --locked --lib -- tui::fuzzy_match:: tui::model_search:: tui::model_menu:: tui::model_column::
```

The oracle check imports the original pinned TypeScript case generator,
listings and oracle in a temporary directory, then compiles the actual Rust
matcher against those answers. It agreed on 41,733 individual matches and
1,182 listings, including all 95 edge cases, 20,000 differential inputs,
prefix and uppercase probes, 400 large field cases, 1,150 seeded listings
and the 32 model and skill queries as pure calls with a synthetic skill root.
The TSV of inputs and expected answers hashed to
`f4f2ba15b9f1a8ba7c6b670def555536868b6cac782f73313c399741e9b219a0`.
The upstream TLC model checker, Zig mutation campaigns and live skills
menu were outside this check.

For the expanded pair use the REPIN harness
(`capture.sh` SHA-256 `e5e891603387a1001e06dec1b1926a3beabc08aeadd3d23c564afaf2f0db6231`).
Set `FX_BIN` to the verified v0.0.20 executable. `compare.py` reports the
whole-screen differences and checks the model rows including attributes.

```sh
export FXCAP_SCENARIOS="$PWD/$R" FX_AUTO_UPGRADE=0
export XFX_BIN="$PWD/target/release/xfx"
out=$(mktemp -d)
scripts/fxcap/capture.sh fx m2-1-ranking 40x120 "$out/fx"
scripts/fxcap/capture.sh xfx m2-1-ranking 40x120 "$out/xfx"
python3 -I "$R/compare.py" "$out/fx" "$out/xfx"
```

## Local checks at the code revision

| Check | Observed result |
| --- | --- |
| Targeted tests, fmt, Clippy with warnings denied, default and fault-injection | 69 tests passed, both lint runs and formatting clean |
| `cargo test --locked --all-targets` | 6,105 passed, 8 ignored, 0 failed |
| Fault-injection TUI and library tests | 217 and 5,175 passed respectively, 7 library tests ignored |
| Both release builds, CLI and TUI smoke | 47 checks and 1,167 checks across 37 TUI scenarios plus the oracle, 0 failures |
| Environment read, identity, no-stubs, no-secrets, no-local-paths and preview contract checks | Passed |
| Environment self-test, preview contract mutation, local paths, early stop and gate environment tests | 68, 54, 31, 15 and 95 cases respectively, all passed |

The first run exposed two Clippy errors in the test generator and formatting
drift. An additional red test reproduced a UTF-16 slice ending halfway
through a surrogate pair. The generator now reproduces the encoded replacement
character. The original eight inline fuzz seeds also run in the Rust suite.

A local optimized harness used the pinned driver's realistic items and
queries with seed 20261041. In adjacent runs, the best of seven scans over
5,000 items averaged 8.085 ms per query with per-byte branching and 3.870 ms
after precomputing masks. For 64 KiB pastes the latter took 0.939, 0.975
and 1.377 ms for a token, everyday prose and matching vocabulary respectively
(best of three). These are local timings under shared load.
