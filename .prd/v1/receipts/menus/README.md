# Menus of fx v0.0.21

Status: in progress.

## Keys that leave a menu

One place decides them for every menu (`Shell::leave_menu`).

| Menu | Esc | Ctrl+C | Ctrl+D |
|---|---|---|---|
| `/help`, `/settings`, `/model`, `/resume`, `/skills` | closes | closes | closes on an empty search, else deletes forward |
| `/effort` | closes | closes | closes |
| `/usage` | details to the list, then closes | clears a typed search, then closes | as Esc on an empty search, else deletes forward |
| `/mcp` | a server to the list, then closes | closes | closes on an empty search, else deletes forward |
| `/fork`, `/status`, `/permissions`, `/statusline`, `/workspace` | closes | closes | closes |

Closing drops what was typed as the search and gives back what the composer held before, with its
pictures and pasted blocks. A key that closes a menu is not the first of the two that leave xfx.
