# M2-2 shared menus and live catalog search

Measured 2026-12-21 on xfx main after #118, against fx v0.0.20.

## Contract

The slash picker and skills menu use a shared menu-frame layout. The frame keeps
item rows terminal-safe, measures columns across the filtered catalog, reserves
an overflow row and keeps narrow widths bounded. Slash, skills, help, settings
and sessions read the current composer query. MCP server/tool fuzzy filtering
remains an open follow-up. The retired startup-scrollback setting refuses with
`usage: /settings` and is absent from the settings catalog.

## Verification

- Integrated library suite passed 5,245 tests with 7 ignored.
- Focused menu tests passed 115 tests.
- Clippy passed with warnings denied.
- Regression tests cover `/mdl`, live slash and skill filtering, menu frame width
  bounds, settings search and retired settings arguments.
- M2-6 was verified separately. Shell-owned shortcut and Ctrl+O follow-up is
  recorded in SH-M2.
