---
title: M2-4 effort and usage menu filtering
type: receipt
tags: [xfx, tui, phase6, menus]
---

# M2-4 menu filtering

Base `31d327b2a`, branch `p6/m2-4-menus`, Rust 1.100.1.

## Changes

- `EffortMenu` now exposes a shared fuzzy-filter query over offered levels.
  Non-matching levels render as an empty list, arrows navigate filtered rows,
  and clearing the query restores the pre-query selection when it remains.
- `usage_menu::Screen` now owns its live model query and exposes filtered rows
  through the shared `fuzzy_match::Filter`. Query clear resets the selected row.
  Shell dispatch remains SH-M2 ownership.
- Existing menu behavior and rendering stay unchanged when the query is empty.

## Verification

- `cargo test --locked --lib -- tui::effort_menu::tests tui::usage_menu::tests`
  passed 33 tests.
- New focused tests cover no matching effort levels, selection restoration,
  usage model filtering and query clearing.
- `git diff --check` passed.
