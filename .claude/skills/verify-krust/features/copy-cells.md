# Copy cells

A user selects a cell or a row in the grid and copies its text with Ctrl+C.

## Sub-features

- `copy-cell` copies the value of the selected cell.
- `copy-after-focus` still copies after a click on the tab or the sidebar.
- `copy-row` copies a row, tab-separated, from its row number.

## How to get to it (user POV)

- Click a cell and press Ctrl+C.
- Click a row's number and press Ctrl+C.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the table.** Two rows, made past krust. `krustctl pg "drop table if exists verify_copy; create table verify_copy(id int primary key, name text); insert into verify_copy values (7,'alpha'),(8,'gamma')"`
- **Open it.** Choose the table in the sidebar. `krustctl click verify-postgres --role "page tab"` `krustctl click verify_copy --role "tree item"` `krustctl wait gamma --role "table cell"`
- **Copy a cell.** Put other text on the clipboard first, so an old copy cannot pass. `krustctl clip --set before` `krustctl click gamma --role "table cell"` `krustctl key ctrl+c` `krustctl clip --is gamma`
- **After a click on the tab.** The cell is still selected, so it still copies. `krustctl clip --set before` `krustctl click verify_copy --role "page tab"` `krustctl key ctrl+c` `krustctl clip --is gamma`
- **After a click in the sidebar.** The same from the tree. `krustctl clip --set before` `krustctl click verify_copy --role "tree item"` `krustctl key ctrl+c` `krustctl clip --is gamma`
- **Copy a row.** Click the row number of the first row. `krustctl clip --set before` `krustctl click 1 --role "table cell"` `krustctl key ctrl+c` `krustctl clip --is "$(printf '7\talpha')"`
- **Keep a picture.** The selection as the user sees it. `krustctl shot copy-cells`
- **Clean up.** Drop the table. `krustctl pg "drop table verify_copy"`

## Gotchas

- A second single click on the selected cell selects the whole row, and Ctrl+C then copies the row.
- A `NULL` cell copies as empty text.
- This proves the X11 clipboard only. The report that led to this recipe was about Windows.
