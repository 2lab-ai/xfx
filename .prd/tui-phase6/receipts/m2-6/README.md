---
title: M2-6 file picker index fallback
type: receipt
tags: [xfx, tui, phase6, file-picker]
---

# M2-6 — @ missing-folder index search

Base: 774bf1c6 · implementation: 0e5ae9514dd2e2704eded7d8204b3fcf0763af02
Reference: fx v0.0.20 (1da8221ca)

## Contract

A relative @folder/name whose parent folder does not exist falls back to the workspace
index. Anchored paths such as ./, ../, / and ~/ remain directory listings and retain
their unavailable result when the directory cannot be read. A bare @ puts root AGENTS.md
and CLAUDE.md files before the index's ordinary byte order when present. The existing
index worker, stop flag and 100,000-file cap remain in force.

Recent prompts and edited paths are left to the next shell-wiring unit because they
require shell.rs ownership. This receipt does not claim full recent-file ordering.

## Verification

- Four regression cases cover missing relative parent fallback, anchored-path behavior,
  root instruction ordering and the file cap.
- cargo test --locked --lib -- tui::file_index::tests tui::file_picker::tests passed
  90 tests with 0 failures.
- Rust 1.99.1 Clippy with warnings denied and cargo fmt --check passed.
- The production diff contains only src/tui/file_index.rs.
