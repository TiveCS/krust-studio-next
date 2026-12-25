# Run SQL

A user opens a query tab, writes SQL, runs it, and reads the rows or the server's error.

## Sub-features

- `sql-run` runs the statement under the cursor and shows its rows.
- `sql-write` runs a statement that changes data.
- `sql-error` shows the server's message.

## How to get to it (user POV)

- Press Ctrl+N, or choose the `New query` button in the sidebar header.
- Press Ctrl+Enter, or choose `Run`.

## Driving it with krustctl

Preconditions: the baseline.

- **Connect.** `krustctl pg "drop table if exists verify_sql"` `krustctl click verify-postgres --role "page tab"` `krustctl wait type_matrix --role "tree item"`
- **Open a query tab.** Choose the button in the sidebar header. `krustctl click "New query"` `krustctl wait "Query 1" --role "page tab"`
- **Run a query.** Type it and press Ctrl+Enter. `krustctl type "select 40 + 2 as answer"` `krustctl key ctrl+Return` `krustctl wait "Result 1 (1 row)"` `krustctl wait 42 --role "table cell"` `krustctl shot run-sql-result`
- **Change data.** Replace the text and use the `Run` button. `krustctl key ctrl+a` `krustctl type "create table verify_sql as select 5 as n"` `krustctl click Run` `krustctl wait 42 --role "table cell" --gone` `krustctl pg "select n from verify_sql" --is 5`
- **Read an error.** Ask for a table that is not there. `krustctl key ctrl+a` `krustctl type "select * from verify_missing"` `krustctl click Run` `krustctl wait "verify_missing" --part --role label` `krustctl tree --save run-sql-error`
- **Clean up.** Drop the table. `krustctl pg "drop table verify_sql"`

## Gotchas

- The editor adds closing brackets and quotes as you type them. Keep typed SQL free of them, or check the text that results.
- The completion list takes Enter and Tab while it is open. Ctrl+Enter runs the query either way.
- `Run` and `Run script` are different buttons; the name must match exactly.
