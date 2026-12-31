# Select many cells and rows

A user selects a block of cells or a set of rows in the grid, then copies, cuts, pastes, clears, deletes, restores or duplicates all of it. Each change is one step of undo.

## Sub-features

- `select-block` selects cells by a drag, Shift+click and Shift with the arrows.
- `select-rows` picks whole rows by their numbers, with Shift and Ctrl, and all rows with Ctrl+A.
- `copy-block` copies tab-separated text, with or without the column names.
- `paste-past-end` writes a spreadsheet's block over rows and adds new rows after the last one.
- `move-rows` cuts whole rows into new ones, which keep their keys. Copied rows get new keys.
- `bulk-delete` marks, restores and undoes many rows at once.
- `bulk-duplicate` adds a copy of each picked row.

## How to get to it (user POV)

- Drag over cells, or click one and Shift+click another. Drag past the edge to scroll.
- Click a row number. Shift+click for a range, Ctrl+click to add or take out one.
- Press Ctrl+C, Ctrl+X, Ctrl+V, Delete or Ctrl+D, or use the right-click menu. For rows the footer has the same actions.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the table.** Six rows, made past krust. `krustctl pg "drop table if exists verify_many; create table verify_many(id serial primary key, name text not null, note text, qty integer); insert into verify_many(name,note,qty) select 'name '||n, case when n%2=1 then 'note '||n end, n*10 from generate_series(1,6) n"`
- **Open it.** Choose the table in the sidebar. `krustctl click verify-postgres --role "page tab"` `krustctl click verify_many --role "tree item"` `krustctl wait "name 6" --role "table cell"`
- **Drag a block.** From `name 1` to `note 3`. `krustctl drag "name 1" --onto "note 3" --role "table cell"` `krustctl wait "3 rows × 2 columns selected" --part`
- **Copy it.** Another app gets its cells, tab-separated. `krustctl clip --set before` `krustctl key ctrl+c` `krustctl wait "Copied 3 rows × 2 columns"` `krustctl clip --is "$(printf 'name 1\tnote 1\nname 2\t\nname 3\tnote 3')"` `krustctl shot select-block`
- **The menu keeps the block.** Right-click inside it, then copy with the names. `krustctl click "name 2" --role "table cell" --right` `krustctl wait "Set 3 cells to NULL"` `krustctl shot select-block-menu` `krustctl click "Copy with column names"` `krustctl clip --is "$(printf 'name\tnote\nname 1\tnote 1\nname 2\t\nname 3\tnote 3')"`
- **Pick rows apart.** Rows 1, 2 and 4. `krustctl click 1 --role "table cell"` `krustctl click 2 --role "table cell" --hold shift` `krustctl click 4 --role "table cell" --hold ctrl` `krustctl wait "3 rows selected"` `krustctl shot select-rows`
- **Delete and restore them.** From the footer, then with the key, then undo that. `krustctl click Delete --role "push button"` `krustctl wait "3 changes"` `krustctl wait "Undo delete 3 rows"` `krustctl shot select-deleted` `krustctl key Delete` `krustctl wait "3 changes" --gone` `krustctl key ctrl+z` `krustctl wait "3 changes"` `krustctl key ctrl+z` `krustctl wait "3 changes" --gone`
- **Duplicate.** Two rows become two new ones, selected. `krustctl click 5 --role "table cell"` `krustctl click 6 --role "table cell" --hold shift` `krustctl key ctrl+d` `krustctl wait "2 changes"` `krustctl wait "Undo duplicate 2 rows"` `krustctl key ctrl+z` `krustctl wait "2 changes" --gone`
- **Paste past the end.** Three rows from a spreadsheet, on the second last row. `krustctl clip --set "$(printf 'five\t5\r\nsix\t\r\nseven\t7')"` `krustctl click "name 5" --role "table cell"` `krustctl key ctrl+v` `krustctl wait "Pasted 3 rows × 2 columns" --part` `krustctl wait "3 changes"` `krustctl wait seven --role "table cell"` `krustctl shot select-pasted`
- **Apply.** Two rows change and one is new. `krustctl key ctrl+s` `krustctl click "Apply 3 changes"` `krustctl wait "3 changes" --gone` `krustctl wait "7 rows"` `krustctl pg "select name, note, qty from verify_many where id > 4 order by id" --is "five|5|50\nsix||60\nseven|7|"`
- **Move and copy a row.** Cut row 6 into a new row: it keeps its `id`. Copy row 5 into another: it gets a new one. `krustctl click 6 --role "table cell"` `krustctl key ctrl+x` `krustctl click "Add row"` `krustctl key Escape` `krustctl click new --role "table cell"` `krustctl key ctrl+v` `krustctl wait "Pasted 1 row × 4 columns" --part` `krustctl click 5 --role "table cell"` `krustctl key ctrl+c` `krustctl click "Add row"` `krustctl key Escape` `krustctl click new --role "table cell" --nth -1` `krustctl key ctrl+v` `krustctl wait "1 generated column skipped" --part` `krustctl wait "3 changes"` `krustctl shot select-moved` `krustctl key ctrl+s` `krustctl click "Apply 3 changes"` `krustctl wait "3 changes" --gone` `krustctl pg "select string_agg(case when id > 7 then 'new' else id::text end || name, ',' order by id) from verify_many where id > 4" --is "5five,6six,7seven,newfive"`
- **Copy a NULL inside krust.** It stays `NULL`, and does not turn into empty text. `krustctl click "name 2" --role "table cell"` `krustctl key Right ctrl+c` `krustctl click "note 1" --role "table cell"` `krustctl key ctrl+v` `krustctl wait "1 change"` `krustctl key ctrl+s` `krustctl click "Apply 1 change"` `krustctl wait "1 change" --gone` `krustctl pg "select note is null from verify_many where id = 1" --is t`
- **Clean up.** Drop the table. `krustctl pg "drop table verify_many"`

## Gotchas

- A cell's number and a row's number are both table cells, and the `id` column can hold the same text. The first match is the row number.
- The rows stay selected after Delete, so Delete again takes the marks back.
- New rows from a paste sit after the last row; Add row and Duplicate put theirs on top.
- The outline is drawn, not a control: check it in the screenshot.
