# Value editor

A large dialog shows one long text or JSON value. JSON opens formatted to read, and the stored value keeps its bytes until the user saves an edit. In a table a save waits for Review & apply. In Redis it applies at once.

## Sub-features

- `value-read` opens a value, formats it and leaves it as it was.
- `value-edit` changes a table cell through Review & apply.
- `value-redis` changes a Redis value.
- `value-broken` shows where JSON breaks and asks before an edit is lost.
- `value-read-only` shows a query result.

## How to get to it (user POV)

- Double-click a long, multi-line or JSON cell, or select it and press Enter or F2. Other cells open the inline editor.
- Select a cell and press Shift+Enter, or choose `Open in editor` in its right-click menu. In a query result, Shift+Enter or a double-click.
- In a Redis key, choose the `Open in editor` button of a value, or double-click the value.

## Driving it with krustctl

Preconditions: the baseline.

- **Make the values.** A `json` cell, a text cell with Windows line ends, and a Redis hash, made past krust. `krustctl pg "drop table if exists verify_values; create table verify_values(id int primary key, doc json, note text); insert into verify_values values (1, '{\"z\": 1.10, \"a\": [1, 2]}', E'one\\r\\ntwo')"` `krustctl redis del verify:order` `krustctl redis hset verify:order doc '{"$id":"1","Price":149000.00}' --is 1`
- **Read a JSON cell.** Double-click it. It opens formatted, with nothing to save. `krustctl click verify-postgres --role "page tab"` `krustctl click verify_values --role "tree item"` `krustctl wait "1 row"` `krustctl click '{"z": 1.10, "a": [1, 2]}' --role "table cell" --double` `krustctl wait "doc · row id 1"` `krustctl wait "Valid JSON"` `krustctl wait "No changes"` `krustctl key ctrl+a` `krustctl key ctrl+c` `krustctl clip --is "$(printf '{\n  "z": 1.10,\n  "a": [\n    1,\n    2\n  ]\n}')"` `krustctl shot value-editor-json`
- **Close it.** Escape closes without a question, and no change waits. `krustctl key Escape` `krustctl wait "Valid JSON" --gone` `krustctl wait "Review & apply" --gone`
- **Edit the cell.** Shift+Enter opens it again. Paste another text over it and press Ctrl+S. `krustctl key shift+Return` `krustctl wait "Valid JSON"` `krustctl clip --set "$(printf '{\n  "z": 2.50,\n  "a": []\n}')"` `krustctl key ctrl+a` `krustctl key ctrl+v` `krustctl wait "lines changed" --part` `krustctl key ctrl+s` `krustctl wait "1 change"` `krustctl pg "select doc from verify_values" --is '{"z": 1.10, "a": [1, 2]}'`
- **Edit text with Windows line ends.** The menu opens the text, and the end of the text gets a line. `krustctl click "one↵two" --role "table cell" --right` `krustctl click "Open in editor" --role "menu item"` `krustctl wait CRLF --part` `krustctl key ctrl+End` `krustctl key Return` `krustctl type three` `krustctl wait "1 line changed"` `krustctl click Save`
- **Apply.** Both edits reach Postgres: the JSON on one line with its spaces, the text with its line ends. `krustctl key ctrl+s` `krustctl click "Apply 1 change"` `krustctl wait "1 change" --gone` `krustctl pg "select doc, replace(replace(note, chr(13), 'R'), chr(10), 'N') from verify_values" --is '{"z": 2.50, "a": []}|oneRNtwoRNthree'`
- **Read a Redis value.** Open it, try both layouts, and close it. `krustctl click verify-redis --role "page tab"` `krustctl click verify --role "tree item"` `krustctl click verify:order --role "tree item"` `krustctl wait "1 field"` `krustctl click "Open in editor" --role "push button"` `krustctl wait "Field doc"` `krustctl click Minify` `krustctl click Format` `krustctl wait "No changes"` `krustctl key Escape` `krustctl wait "Field doc" --gone` `krustctl redis hget verify:order doc --is '{"$id":"1","Price":149000.00}'`
- **Break the JSON.** Type after the last character of line 2. The line is named, and Escape asks before the edit is lost. `krustctl click "Open in editor" --role "push button"` `krustctl wait "Field doc"` `krustctl key Down` `krustctl key End` `krustctl key BackSpace` `krustctl wait 'Line 3, column 3: a comma is missing before "Price"'` `krustctl shot value-editor-broken` `krustctl key Escape` `krustctl wait "Discard 1 changed line?"` `krustctl click Cancel`
- **Mend it and save.** Put the comma back and change the price. `krustctl type ","` `krustctl wait "No changes"` `krustctl key Down` `krustctl key End` `krustctl type 5` `krustctl key ctrl+s` `krustctl wait "Saved field"` `krustctl redis hget verify:order doc --is '{"$id":"1","Price":149000.005}'`
- **Read a query result.** Shift+Enter on the cell. There is no Save. `krustctl click verify-postgres --role "page tab"` `krustctl click "New query"` `krustctl wait "Query 1" --role "page tab"` `krustctl type "select note as answer from verify_values"` `krustctl key ctrl+Return` `krustctl wait "Result 1 (1 row)"` `krustctl click "one↵two↵three" --role "table cell" --nth -1` `krustctl key shift+Return` `krustctl wait "Read only"` `krustctl wait "Query results are read only"` `krustctl wait Save --gone` `krustctl shot value-editor-read-only` `krustctl click Copy` `krustctl clip --is "$(printf 'one\ntwo\nthree')"` `krustctl click Close --role "push button"` `krustctl wait "Read only" --gone`
- **Clean up.** Drop the table and the key. `krustctl pg "drop table verify_values"` `krustctl redis del verify:order --is 1`

## Gotchas

- A single click on a selected cell selects its whole row, and Shift+Enter then opens nothing. Close the dialog and press the key again instead.
- MariaDB's `json` is `longtext`. A `NULL` there opens the inline editor, and Shift+Enter opens the dialog.
- The size at the top right is what a save would write, not the size of the text on screen.
- `krustctl clip` reads Windows line ends as plain ones, so it cannot prove them. Ask the database.
- The editor adds closing brackets and quotes to typed JSON. Paste a whole document instead.
