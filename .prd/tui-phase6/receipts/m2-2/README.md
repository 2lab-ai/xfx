# M2-2 shared menus and live catalog search

Measured 2026-12-21 on xfx main after #118, against fx v0.0.20.

## Contract

The slash picker and skills menu use a shared menu-frame layout. The frame keeps
the title and item rows terminal-safe, measures columns across the filtered
catalog, reserves an overflow row, and keeps narrow widths bounded. Slash, skills, help, settings and sessions read the current composer query when the
shell reconciles the band. MCP remains on its existing list/tool filter path and is
tracked as an open follow-up because its server and tool rows need the same fuzzy Filter. The retired startup-scrollback setting is
refused with usage: /settings and is absent from the settings catalog.

## Verification

- cargo test --locked --lib passed 5,195 tests with 7 ignored.
- Focused slash/skills/help/settings/session menu tests passed 115 tests.
- cargo clippy --locked --all-targets -- -D warnings passed.
- Regression tests cover /mdl, live slash and skill filtering, menu frame width
  bounds, settings search and retired settings arguments.
- M2-6 was verified separately in receipts/m2-6. M2-3 model facts and credits
  remain a separate unit. Shell-owned shortcut and Ctrl+O integration remains SH-M2.
