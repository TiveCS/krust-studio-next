# Panes and windows

A user puts tabs side by side, drags them between panes, moves one to a window of its own, and finds every window and pane again after a restart.

## Sub-features

- `split-menu` splits a tab right or down from its menu.
- `split-drag` drags a tab to an edge, with a tinted half and a label that says what the drop does.
- `window-move` moves a tab with a pending edit to a new window.
- `window-drop` drops a tab outside the window, which opens a window for it.
- `window-close` asks before a close drops edits, for this window or for all.
- `window-restart` brings the panes and windows back after a crash.
- `window-reopen` brings the tabs of a closed window back.
- `window-shared` keeps two windows on one connection in step: the Redis database, and a disconnect.

## How to get to it (user POV)

- Right-click a tab and choose `Split right`, `Split down` or `Move to new window`.
- Press Ctrl+\, or choose the split button at the end of a tab strip.
- Drag a tab to an edge of a pane, onto a strip, or out of the window.
- Choose `Back to main window` in the title bar of another window.

## Driving it with krustctl

Preconditions: the baseline.

- **Connect.** Make a table to edit, then open it and a query. `krustctl pg "drop table if exists verify_panes; create table verify_panes (id int primary key, note text); insert into verify_panes values (1, 'one'), (2, 'two')"` `krustctl click verify-postgres --role "page tab"` `krustctl wait verify_panes --role "tree item"` `krustctl click verify_panes --role "tree item"` `krustctl wait one --role "table cell"` `krustctl click "New query"` `krustctl wait "Query 1" --role "page tab"` `krustctl type "select 1 as one"`
- **Open the tab menu.** `krustctl click "Query 1" --role "page tab" --right` `krustctl wait "Move to new window" --role "menu item"` `krustctl shot panes-tab-menu` `krustctl key Escape`
- **Drag to split.** Drag the table to the right edge, look at the tinted half, and let go. `krustctl drag verify_panes --role "page tab" --to right --shot panes-drag` `krustctl wait one --role "table cell"` `krustctl wait "Write SQL…" --role entry` `krustctl shot panes-two`
- **Edit in one pane.** `krustctl click one --role "table cell" --double` `krustctl key ctrl+a` `krustctl type "from window 2"` `krustctl key Return` `krustctl wait "1 change"`
- **Go from an open cell to the query.** The SQL editor gets what is typed next. `krustctl click two --role "table cell" --double` `krustctl click "Write SQL…" --role entry` `krustctl key ctrl+a` `krustctl type "select 40 + 1 as typed"` `krustctl key ctrl+Return` `krustctl wait 41 --role "table cell"`
- **Move the edit to a new window.** `krustctl click verify_panes --role "page tab" --right` `krustctl click "Move to new window"` `krustctl wait "Window 2"` `krustctl wait "from window 2" --role "table cell" --window "krust · Window 2"` `krustctl shot panes-window --window "krust · Window 2"` `krustctl shot panes-windows --screen`
- **Close krust with the edit pending.** It asks in the main window. Keep it. `krustctl close` `krustctl wait "Discard 1 change?" --window krust` `krustctl shot panes-close-asks` `krustctl click Cancel --window krust --nth -1`
- **Apply in the other window.** `krustctl click "Review & apply" --window "krust · Window 2"` `krustctl click "Apply 1 change" --window "krust · Window 2"` `krustctl wait "Review & apply" --gone --window "krust · Window 2"` `krustctl pg "select note from verify_panes where id = 1" --is "from window 2"`
- **Drop a tab outside.** A running query goes along and ends there. `krustctl click "Query 1" --role "page tab" --window krust` `krustctl click "Write SQL…" --role entry --window krust` `krustctl key ctrl+a` `krustctl type "select 7 * 6 as answer from pg_sleep(2)"` `krustctl key ctrl+Return` `krustctl drag "Query 1" --role "page tab" --to out` `krustctl wait "Window 3"` `krustctl wait 42 --role "table cell" --window "krust · Window 3"`
- **Split it there, then crash.** `krustctl click "New query" --window "krust · Window 3"` `krustctl key ctrl+backslash` `krustctl wait "Query 2" --role "page tab" --window "krust · Window 3"` `krustctl restart --kill`
- **Find it all again.** Connect once, in the main window. `krustctl wait "Window 3"` `krustctl click verify-postgres --role "page tab" --window krust` `krustctl wait verify_panes --role "page tab" --window "krust · Window 2"` `krustctl wait "Query 1" --role "page tab" --window "krust · Window 3"` `krustctl wait "Query 2" --role "page tab" --window "krust · Window 3"` `krustctl shot panes-restarted --window "krust · Window 3"`
- **Go back.** `krustctl click "Back to main window" --window "krust · Window 3"` `krustctl wait "Window 3" --gone` `krustctl wait "Query 2" --role "page tab" --window krust`
- **Close a window and take its tab back.** `krustctl close --window "krust · Window 2"` `krustctl wait "Window 2" --gone` `krustctl click "Query 2" --role "page tab" --window krust` `krustctl key ctrl+shift+t` `krustctl wait verify_panes --role "page tab" --window krust`
- **Put the Redis console in a window.** A key in each database. `krustctl redis set verify_in0 a --is OK` `krustctl redis eval "redis.call('select', 1) return redis.call('set', 'verify_in1', 'b')" 0 --is OK` `krustctl click verify-redis --role "page tab" --window krust` `krustctl wait verify_in0 --role "tree item" --window krust` `krustctl click verify_in0 --role "tree item" --window krust` `krustctl click "Command console" --window krust` `krustctl click Console --role "page tab" --right --window krust` `krustctl click "Move to new window" --window krust` `krustctl wait "Window 2"`
- **Switch the database there.** The main window lists DB 1 and closes the key of DB 0. `krustctl type "select 1"` `krustctl key Return` `krustctl wait verify_in1 --role "tree item" --window krust` `krustctl wait "DB 1" --window krust` `krustctl wait verify_in0 --role "page tab" --gone --window krust` `krustctl shot panes-redis --screen`
- **Switch it back in the main window.** The console follows. `krustctl click "DB 1" --window krust` `krustctl click "DB 0" --window krust` `krustctl wait verify_in0 --role "tree item" --window krust` `krustctl click "Enter a Redis command (e.g. PING, GET my:key)" --window "krust · Window 2"` `krustctl type "get verify_in0"` `krustctl key Return` `krustctl wait '"a"' --part --window "krust · Window 2"`
- **Disconnect in one window, press a key in the other.** `krustctl click Disconnect --window krust` `krustctl wait Console --role "page tab" --gone --window "krust · Window 2"` `krustctl shot panes-disconnected --window "krust · Window 2"` `krustctl key ctrl+p` `krustctl wait "New connection" --window "krust · Window 2"` `krustctl key Escape`
- **Clean up.** `krustctl pg "drop table verify_panes"` `krustctl redis del verify_in0 --is 1` `krustctl redis eval "redis.call('select', 1) return redis.call('del', 'verify_in1')" 0 --is 1`

## Gotchas

- Every window has the same controls. Pass `--window krust` or `--window "krust · Window 2"` when a name shows in more than one.
- A window can cover another. `click`, `shot --window` and `close` bring theirs to the front first; `key` and `type` go to the window in front.
- `close` presses Alt+F4, which openbox turns into the close button. The close button that krust draws itself, on desktops without a title bar of their own, is not driven here.
- SQL and a dragged divider are saved after a pause of 1 s. A crash sooner loses that change.
