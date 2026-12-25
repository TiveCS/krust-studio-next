# Edit rows

A user edits cells and marks rows for delete in the grid. The changes wait, can be undone and redone, and reach the database only through Review & apply.

## Sub-features

- `edit-cell` changes a value in place.
- `edit-delete` marks a row for delete.
- `edit-undo` takes one action back, and redo brings it back.
- `edit-apply` shows the SQL and runs it in one transaction.

## How to get to it (user POV)

- Double-click a cell, or select it and press Enter or F2. Long, multi-line and JSON values open the [value editor](./value-editor.md) instead.
- Select a row's cell and press Delete, or use the trash button or the right-click menu.
- Press Ctrl+Z and Ctrl+Shift+Z, or use the buttons before the change count.
- Press Ctrl+S, or choose `Review & apply`.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the table.** Three rows, made past krust. `krustctl pg "drop table if exists verify_rows; create table verify_rows(id int primary key, name text not null, note text); insert into verify_rows values (1,'alpha','first'),(2,'beta',null),(3,'gamma','third')"`
- **Open it.** Connect and choose the table in the sidebar. `krustctl click verify-postgres --role "page tab"` `krustctl click verify_rows --role "tree item"` `krustctl wait "3 rows"` `krustctl wait NULL --role "table cell"` The missing note shows as `NULL`.
- **Edit a cell.** Double-click `alpha`, type a new value, press Enter. `krustctl click alpha --role "table cell" --double` `krustctl key ctrl+a` `krustctl type ALPHA` `krustctl key Return` `krustctl wait "1 change"` `krustctl wait ALPHA --role "table cell"`
- **Delete a row.** Select `beta` and press Delete. `krustctl click beta --role "table cell"` `krustctl key Delete` `krustctl wait "2 changes"` `krustctl wait "Undo delete row"`
- **Undo and redo.** Take the delete back, then bring it again. `krustctl key ctrl+z` `krustctl wait "1 change"` `krustctl wait "Redo delete row"` `krustctl key ctrl+shift+z` `krustctl wait "2 changes"`
- **Nothing is written yet.** The table is as it was. `krustctl pg "select name from verify_rows order by id" --is "alpha\nbeta\ngamma"`
- **Review.** Open Review & apply. `krustctl key ctrl+s` `krustctl wait "Review 2 changes"` `krustctl shot edit-rows-review`
- **Apply.** Run the changes. `krustctl click "Apply 2 changes"` `krustctl wait "2 changes" --gone` `krustctl wait "2 rows"`
- **Check the table.** The edit and the delete are in Postgres. `krustctl pg "select * from verify_rows order by id" --is "1|ALPHA|first\n3|gamma|third"` `krustctl tree --save edit-rows-applied`
- **Clean up.** Drop the table. `krustctl pg "drop table verify_rows"`

## Gotchas

- The apply button's name holds the count: `Apply 2 changes`, not `Apply`.
- Controls behind an open dialog stay in the tree. A click on one closes the dialog and does nothing else.
- An apply ends the undo history, so `Undo …` is gone after it.
- The status bar can read `Rows 0–0 of 3` until the pointer moves over the grid.
