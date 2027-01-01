# krust studio plan

## Goal

Build a lightweight desktop data studio with a modern UI. It replaces Beekeeper Studio for daily work on four store types: MariaDB, Postgres, Redis, and S3-compatible object storage.

For the SQL stores, a user can:

- browse tables with filter, search, sort, and paging,
- insert, update, and delete rows,
- run SQL in an editor and read the results,
- dump a database to a file and restore it from a file.

For Redis, a user can browse keys by pattern, read and edit values of every core type, and run commands. For S3, a user can browse buckets and prefixes, search, upload, download, and delete objects. Every connection can go through an SSH tunnel.

## Definition of done

v1 is done when this scenario passes on Windows against the stores in `dev/compose.yaml`. GPUI window tests (`gpui_kit::test`) render the real app views and drive them with pointer and keyboard input. A manual run of the release build repeats steps 1, 2, and 3.

1. Create one connection per store. Each connection test succeeds. The app stores each password in the OS keychain, not in a file.
2. Postgres and MariaDB: open the `type_matrix` table. Every column shows the value from the seed file. Filter, search, and sort change the rows that the grid shows. The grid scrolls through `big_table` (1,000,000 rows) without loading all rows.
3. Insert a row, update a cell, and delete a row, then apply. A direct query to the database shows the three changes.
4. Run `SELECT` and `UPDATE` statements in the SQL editor. Cancel a `SELECT pg_sleep(30)` and a `SELECT SLEEP(30)`. Both stop within 2 seconds.
5. Dump each SQL database, drop it, restore it, and compare row counts and a checksum per table. The values match. While the dump and the restore run, the app stays responsive: other tabs scroll and accept clicks.
6. Redis: find keys by pattern, then edit a string, a hash, a list, a set, a sorted set, and a TTL. `redis-cli` confirms each change.
7. S3 on MinIO: list buckets, open a prefix, upload a file, download it, and delete it. The downloaded file has the same SHA-256 as the uploaded file.
8. Connect through the SSH bastion to `pg_private`, a Postgres that the host cannot reach directly. Browse a table.

## Decisions

| Decision | Choice | Status |
| --- | --- | --- |
| UI framework | GPUI with gpui-kit | Decided after `S0` (2026-12-12). The fallback is Tauri 2 with React. |
| Dump method | Call `pg_dump`, `pg_restore`, `psql`, `mariadb-dump`, and `mariadb` | Decided by the operator. |
| SSH tunnels | In v1 | Decided by the operator. |
| Windows | One main window with split panes; any tab or pane can move to its own window | Decided by the operator. |

### Why GPUI

gpui-kit is the component library that Longbridge builds on GPUI, the UI framework from Zed. Version 0.13.0 depends on the `gpui-pre` 0.3.16 crate family and re-exports it as `gpui_kit::*`. The repo had a commit on 2026-12-11. These facts come from reading the gpui-kit source at that commit.

- The whole app is Rust. The Tauri design needs an IPC layer, generated TypeScript types, and JSON copies of every result page. GPUI removes all three.
- gpui-kit has the parts a data studio needs. `DataTable` has virtual scrolling, resizable and movable columns, and cell selection. `Editor` has Tree-sitter highlighting with a `tree-sitter-sql` feature. `Dock` has tabs, splits, and saved layouts. It also has `Tree`, a command palette, and light and dark themes.
- SQL autocomplete needs no language server. `CompletionProvider` in `crates/base/src/input/editor/lsp/completions.rs` is a plain Rust trait. The app implements it with schema data that it already holds.
- Longbridge Pro, a commercial trading app with dense tables, ships on gpui-kit.

### Risks of GPUI

- GPUI is pre-1.0 and allows breaking changes. The app pins exact versions and upgrades gpui-kit and GPUI together.
- `DataTable` has no built-in cell editor. It emits `DoubleClickedCell`, and the table delegate renders each cell through `render_td`. The app renders an input in the edited cell. `S0` proves this path.
- Tests run inside the process with `gpui_kit::test`. No WebDriver tool drives a GPUI app from outside.
- Rebuilds take longer than Vite hot reload, and styling goes through theme tokens instead of CSS.

## Stack

| Layer | Choice | Reason |
| --- | --- | --- |
| UI | `gpui-kit` =0.13.0 only (it re-exports GPUI), rustc pinned to 1.100.1 in `rust-toolchain.toml` | See "Why GPUI" and the `S0` findings. |
| Crates | `core` for drivers and domain logic, `app` for the GPUI views | `core` has no UI types. Tests run without a window, and the fallback to Tauri keeps all of `core`. |
| Postgres driver | `tokio-postgres` | Gives a cancel token and raw protocol access. |
| MariaDB driver | `mysql_async` | Supports MariaDB and MySQL. Query cancel uses `KILL QUERY` on a second connection. |
| Redis driver | `redis` crate with tokio | `SCAN`, pipelines, and every core data type. |
| S3 client | `aws-sdk-s3` with a custom endpoint and path-style addressing | Works with MinIO, R2, and other S3-compatible stores. Supports presigned URLs and multipart upload. |
| SSH | `russh` | Pure Rust SSH client with local port forwards. Supports password, key file, and agent auth. |
| Secrets | `keyring` crate | Windows Credential Manager, macOS Keychain, and Linux Secret Service. |
| Async bridge | One tokio runtime in `core` | GPUI runs its own executor. Each `core` call runs on tokio and returns its result to a GPUI task. `S0` proves this bridge. |

## Core data shapes

Every later PR depends on these shapes, so PR `P1` defines them before any view work.

**Connection config.** A tagged enum. Each store type gets its own variant, so a Redis connection cannot carry a SQL database name. Each variant has an optional `SshTunnel`.

	enum ConnectionConfig {
		Postgres(SqlConfig),
		MariaDb(SqlConfig),
		Redis(RedisConfig),
		S3(S3Config),
	}

**Sessions by family.** The app does not force one trait over all four stores. SQL stores share a `SqlDriver` trait. Redis and S3 each get their own module. An open session is an enum `Session { Sql(..), Redis(..), S3(..) }` in a registry keyed by connection id.

**Cell values travel as text.** A result set is a list of columns plus rows of cells. A cell is `Null`, `Text(String)`, or `Bytes { len, preview }`. Each column carries its database type name and a `ColumnKind` (`Bool`, `Integer`, `Decimal`, `Float`, `Text`, `Json`, `Temporal`, `Uuid`, `Binary`, `Array`, `Other`). Text keeps `bigint` and `numeric` values exact. It also makes edits lossless, because the database casts the text back to the column type.

**Filters are a tree, not a string.** `Filter = And(Vec<Filter>) | Or(Vec<Filter>) | Cond { column, op }`, where each `op` carries the values it needs (`Eq(value)`, `In(values)`, `IsNull`). A pure function compiles a filter into a parameterized `WHERE` clause per dialect. User values never reach the SQL string. Identifiers go through one quoting function per dialect.

**Edits are a change set.** `RowChange = Insert { values } | Update { key, changes } | Delete { key }`, where `key` is the primary key. A pure function compiles a change set into statements per dialect. The app shows the statements, then applies them in one transaction. A table without a primary key opens read-only.

## UI spec

The screens live on the Troupe canvas in `design.figcraft`. Each feature has one row, with its states from left to right. This section records the behaviour the screens cannot show. When the canvas and this section disagree, this section wins, and the canvas gets fixed.

### Look and type

- Dark first, Zed / Linear feel, compact: 28 px grid rows, 13 px UI text. Dark only: no light mode (operator decision, 2026-12-12).
- Colors come from the `Krust` token collection. Background `#07080A`, panel `#0B0C0E`, elevated `#121316`, accent rust `#F07A3A`, danger `#F2555A`, warning amber `#E5B54B`.
- UI font Geist. Code, ids, numbers, dates, UUIDs and paths in JetBrains Mono. Names, emails, enums and notes in Geist. `NULL` is a muted mono token, so it looks different from the string `"NULL"`.
- Icons are lucide.
- See "UI rules" in `AGENTS.md` (operator, 2026-12-17): database concepts keep the database's own terms (`AUTO_INCREMENT`, `NULL`, `ON DELETE`, `CASCADE`), app actions are short verbs ("Remove item", not "LREM"), long lists get a search box, and there is no hand-holding text.
- A control is labelled, or has a hover hint when space is tight (for example the S3 "ETag" hint).

### Shell (canvas row 7)

- Left to right: a rail with one icon per connection, an object tree for the active connection, then tabs. `Ctrl K` (and `Ctrl P`) opens a palette that searches tables, Redis keys, S3 objects and actions across all connections. Typing a table name and pressing Enter opens its tab.
- Each connection has a color (8 presets) and an icon (12 curated icons, plus "More…" with search). The default is the store kind: Postgres blue database, MariaDB teal database, Redis red layers, S3 amber cloud.
- Splits: any tab can split right or down, by the tab menu, by `Ctrl \`, or by dragging the tab to an edge of a pane. While a tab is dragged, the target half shows an accent tint and a "Drop to split right" label. Panes can mix connections. The focused pane draws a 2 px accent line on its active tab. The sidebar, breadcrumb and status bar follow the focused pane.
- Tab menu: Split right, Split down, Move to new window, Pin tab, Close, Close others, Close tabs to the right, Reopen closed tab.
- Pop-out: "Move to new window", or dropping a tab outside the window, opens a full krust window (rail, sidebar, tabs) with a "Window 2" label and a "Back to main window" button. Connections and SSH tunnels are shared across windows. Each window saves its own layout.
- Side inspectors sit on the right. The user can resize them, collapse them, and double-click the edge to reset the width.

### Activity tray (canvas row 4)

- One tray in the bottom-right corner for uploads, downloads, dumps and restores from every connection.
- While work runs, it shows one row per item with progress, speed, cancel and retry.
- 5 s after the last item finishes, it shrinks to a chip, for example "✓ 12 uploaded | ⟳ Dump shop 48%". Clicking the chip opens the tray again.

### Production connections (canvas row 1)

- The connection dialog has a "Production" switch. It is off by default.
- A Production connection shows a red "Production" tag wherever its name appears.
- Extra guards on a Production connection:
  - Deletes in Review & apply need a tick before Apply turns on.
  - A restore needs the database name typed in.
  - Redis deletes go through Review & apply instead of applying in place.

### Connection dialog (canvas row 1)

- The fields change per store type. S3 asks for endpoint, region, keys, an optional bucket and path-style.
- The SSH section collapses to one row with a switch while it is off.
- Test results and connection errors show inline in the footer, not in a banner. A field's own error ("Connection name is required") shows directly under that field, and a failed save scrolls to the first such field and focuses it (0.1.0 feedback).
- Passwords go to the OS keychain, and the dialog says so under the field.

### Destructive actions (canvas row 9)

- Delete, drop, truncate and remove stay grey at rest. They turn red only on hover or focus.
- The red "Delete" tag in Review & apply is a status label, not a button, so it stays red.

### Table browser and Review & apply (canvas row 2)

- Edits stay pending: changed cells get a marker, deleted rows get a red tint, and the toolbar shows "N changes · Discard · Review & apply".
- Review & apply lists each change, with Undo on each one.
  - The SQL preview starts collapsed ("SQL that will run · N lines") and remembers whether the user last left it open or closed.
  - "Run as one transaction" is on by default.
  - On a Production connection, any delete adds a red "Yes, delete N rows on <connection>" tick box, and Apply stays off until it is ticked.

### SQL editor (canvas row 2)

- Completion rows show `schema.table.column`, then the type, nullability and column comment.

### Redis (canvas row 3)

- Edits apply right away, and a delete asks for confirmation in place. A Production connection routes deletes through Review & apply.

### S3 (canvas row 4)

- Files being uploaded appear in the list as dimmed rows, with a small progress bar, a percentage and "uploading…".
- When an uploaded name already exists, the app asks Replace, Keep both or Skip, with "Apply to all".
- The "ETag" label has a hover hint: for multipart uploads it is not the file's MD5.

### Dump (canvas row 5)

- The setup dialog has two tabs, Settings and Advanced.
  - Settings: the table picker, content, file type, options, save path and the tool check.
  - Advanced: extra flags as free text with a live command preview (see `P7`).
- Hovering a table row shows a content menu: Data and structure, Structure only, Leave out, and "Use this for all tables in <schema>". A table set to Structure only shows a "Structure only" chip.
- A missing or too-old tool replaces the tool check with a card that offers Download, Choose a file, or Check again.
  - While it downloads, the card shows a progress bar and a Cancel button, and Start dump stays off.
  - When it is ready, the card goes back to the one-line tool check ("downloaded by krust").
- The other states: Running (current table, bytes, speed, time left), Finished (file card, "Restore into…"), and Failed (the cause, how to fix it, the tool's message, the partial file deleted, and "Dump again without this table").

### Restore (canvas row 6)

- Before the restore starts, setup shows what will be skipped and why. Examples: a missing extension, or a function whose table is unticked.
- "All or nothing" locks "Stop at the first error" on, with the hint "Always on with All or nothing".
- A plain `.sql.gz` file hides the table picker and shows a note, because only archives can restore single tables.
- When it finishes, the result screen lists the skipped items and offers a fix for each.

### Settings (canvas row 8)

- Settings opens as a dialog with a left menu: General, Appearance, Keyboard, Connections, Tools, Activity, About.
- Tools lists each tool family:
  - per tool: its version, where it came from (downloaded by krust, `PATH`, or a chosen file), its folder and size,
  - a warning when it is too old for a connected server,
  - Remove, for tools krust downloaded,
  - Choose a file, Download another version, and Check again.

## MVP (first milestone)

The operator's first checkpoint is an MVP: connect to Postgres, manage connections, and browse and manage tables. It is `P0`, `P1`, `P3` and `P4`, then `P6` (row editing). In `P3` the dialog offers all four store types, but only Postgres connects; MariaDB, Redis and S3 show "Coming soon" on Test and Connect until `P2`, `P8` and `P9`. Splits, pop-out windows and the activity tray move out of the MVP into a later `P3c`. The operator then tests the MVP on the work laptop, which is slower than the dev machine.

MVP status, 2026-12-15: `P0`, `P1`, `P3`, `P4` and `P6` are built on the `mvp` branch. `P2` (MariaDB) is built on the `p2-mariadb` branch, from `mvp`. The `mvp-fixes` branch, from `p2-mariadb`, fixes four findings (see "MVP fixes" below). `P3b` (SSH tunnels) is built on the `p3b-ssh` branch, from `mvp-fixes`. `P10` (packaging) is built on the `p10-packaging` branch, from `p3b-ssh`, ahead of `P3c`, `P5`, `P7`, `P8` and `P9` at the operator's request. PRs #1 to #5 merged up the stack, and PR #6 (`p3b-ssh` → `main`) landed `P2`, `mvp-fixes`, `P3b` and `P10` on `main` with all CI and Release packaging checks passing. The `dev-build-size` branch (PR #7) trims dev disk usage by combining window tests into one `window` binary and setting dependency debug info to `line-tables-only`. `P5` (SQL editor) is built on `p5-sql-editor`, stacked on `dev-build-size`. `P8` (Redis) is built on `p8-redis`, stacked on `p5-sql-editor`. Keyset page reads for `P4` are on `p4-keyset`, stacked on `p8-redis`. PRs #7 to #11 merged, and PR #11 brought `P8` and the keyset reads to `main`. New work branches from `main`. `v0.1.0` is tagged on `main`; its GitHub release is still a draft. The operator's feedback on it is planned in "0.1.0 feedback" (`F1` to `F5`, with `F4` split into `F4a` to `F4d`, and `P11`). `F1` (with the small UX items of `F2` and `F4`) merged to `main` in PR #16. `F2` is done: its last item, Redis "connect anyway", was declined by the operator. `F4d` (PR #19), `F1b` (PR #20), `F4a` (PR #21), `F5` (PR #23), `F4c` (PR #24), and the `0.2.0` release bump (PR #22) merged, and `v0.2.0` is tagged and published as Latest on GitHub. The `0.2.0` feedback plan landed in PR #25, followed by `F5b` (PR #26), `F6` (PR #27), and `F8` (PR #28) on `main`. `F9` (PR #30) and `F10` (PR #31) merged to `main`. `F4b` (PR #32) bumped the workspace to `0.3.0`, and `v0.3.0` (`F5b`, `F6`, `F8`, `F9`, `F10`, `F4b`) is tagged and published as Latest. The F9 follow-ups (PR #37), the SSH tunnel reopen (PR #38) and `P12` (PR #39, with a fix for an `F10` reconnect race) merged to `main` after `v0.3.0`. Table structure editing merged to `main`: `P11a`, its `core` half (PR #41), and `P11b`, the Structure tab (PR #42). The P11 follow-ups (composite foreign keys, a rename carrying into drafted indexes and keys, value conversion on a Postgres type change, and a lock timeout for structure changes) merged in PR #44. `F3`, `F11` and `F12` shipped in `v0.5.0`; the text default (`F12a`) and the column search (`F12b`) had merged before, in PR #40. `F7`, `F14`, `F17` items 2 to 4 and `P3c` are built on `claude/festive-albattani-xjpnjh`, not on `main` yet. See "Handover" and "0.2.0 feedback". Palette actions, the last open item of `F4c`, merged in PR #43. PR #45 bumped the workspace to `0.4.0`, and `v0.4.0` is tagged and published. PR #46 lets the Release workflow create the tag on a manual run, and PR #47 moves CI to the Node.js 24 actions. The `0.4.0` feedback (`F13` to `F19`) is built except the open items that "Handover" lists; see "0.4.0 feedback".

- End to end, the operator can:
  - Create, edit, test and delete Postgres and MariaDB connections, with the password in the OS keychain, and flag one as Production.
  - Tunnel any Postgres or MariaDB connection through an SSH bastion (password, key file with passphrase, or SSH agent), check host keys against `known_hosts`, and trust unknown host keys before connecting.
  - Connect, browse schemas and tables, and open a table in a tab.
  - Scroll a million rows, sort, filter per column type, search text columns, and count rows.
  - Edit cells (`NULL` apart from empty text), add rows with defaults, and mark rows for delete.
  - Review the changes and their SQL, then apply them in one transaction. A Production delete needs its tick first. A failure rolls back and keeps the edits.
  - Browse Redis: find keys by pattern in a `:` tree loaded by `SCAN`, view and edit string, hash, list, set, sorted set and stream values, set or remove a TTL, switch databases, and run commands in a console. A Production connection sends key deletes through Review & apply.
  - Open SQL editor tabs on Postgres and MariaDB with SQL syntax highlighting, schema-backed completions, statement/selection/script execution, multi-statement result tabs, error line diagnostics, query cancellation, and per-connection query history.
  - Browse S3 buckets and folders, preview, upload (also by drag and drop), download and delete objects, and copy presigned URLs, with an activity tray (`P9`).
  - Read and edit long text and JSON in a large editor (`F3`), see and pick the row behind a foreign key (`F11`), and mix `AND` and `OR` in filter chips (`F12`).
  - On `claude/festive-albattani-xjpnjh`, not on `main` yet:
    - Split the window into panes, and move a tab to its own window (`P3c`).
    - Select many cells and rows, and copy, cut, paste, set `NULL`, delete, restore or duplicate them in one step (`F7`, `F17`).
    - Change a column's type, default, key and foreign key from its own row (`F14`).
- Deferred:
  - `P7` dump and restore.
  - The `Ctrl K` palette and side inspectors (`P3` findings).
- Decided, 2026-12-14:
  - No paid signing certificates. Releases ship unsigned (`P10`).
  - A page read that is slow because the user's table has no index for the sort or the search is the database's cost, and krust accepts it. krust does not create indexes. The 150 ms page target covers the reads krust shapes: key order, filters, and seek reads while scrolling (`P4`).
  - Memory limits compare against idle memory measured in the same run, not a fixed number from `P0`. The same `mvp` build measured 46.9 MB private after the `P4` scroll on 2026-12-13 and 55.3 MB on 2026-12-14, so a fixed number tracks the machine's state more than the code (`P4`).
  - `v0.1.0` is tagged on `main` (`e723434`) and released before `P3c`, `P7` and `P9` (`P10`).
- Open items from the findings:
  - CI ran on PR #1 and PR #6: clippy and tests pass on `ubuntu-latest` and `windows-latest`, including the live Postgres, MariaDB, and SSH (`bastion` + `pg_private`) suites on Linux, and Release packaging passes on Windows, macOS, and Ubuntu 22.04.
  - Only Windows has run. The macOS and Linux keychains are untested (`P3`).
  - Fixed in `mvp-fixes`: no TLS mode checked the server certificate. Verify (`verify-full`) now does. It has not connected to MariaDB with a trusted certificate (`P1`).
  - Page reads take over 150 ms in a sort on a column without an index, and for quick search on `big_table`; each needs an index on the user's table, a cost krust accepts (see "Decided"). Seek reads bring scrolling in key order or a filter to under 5 ms at any depth, and a MariaDB deferred join brings its deepest key-order jump from 431 ms to 111 ms (`P4` keyset findings).
  - In each set of 3 memory runs, one run sometimes starts high (idle private about 46 MB instead of 28 to 30 MB) and stays high. Not investigated (`P4` keyset findings).
  - MySQL 8 has not run at all (`P2`; the live MariaDB suite passed in Linux CI on PR #6).
  - Memory grows slowly past the page cache on long scrolls. Not investigated (`P4`).
  - Column widths last only as long as the tab (`P4`).
  - Windows UI Automation sometimes finds no accessibility tree on a fresh window. Once, the window shrank to its size before DPI scaling (`P4`).
  - Fixed in `mvp-fixes`: an `UPDATE` or `DELETE` that matched no row applied without a word, and closing a tab dropped its pending edits without asking (`P6`).
  - Fixed in `F3`: multi-line text was edited in a single-line input (`P6`).
  - Fixed in `mvp-fixes`: `Label` overrode a parent's text color, which left muted, amber and red text white outside the table browser (`P6`).
  - Saving an edited connection reconnects it and closes its tabs without asking about their pending edits. Deleting a connection asks its own question and then drops them (`mvp-fixes`).
  - Quitting from the macOS app menu may go around the window's close prompt. Not built or run (`mvp-fixes`).
  - The CA certificate field sits below the fold of the connection dialog until the form scrolls (`mvp-fixes`).
  - Posted, background input to the window lost keys on the first edit after launch. Real input was not tried (`P6`).
  - SSH agent authentication compiles for Windows (`SSH_AUTH_SOCK`, OpenSSH named pipe, Pageant) and Unix (`SSH_AUTH_SOCK`) but has not run against a live agent (`P3b`).
  - On MariaDB, `TlsMode::VerifyFull` over an SSH tunnel verifies the certificate against `127.0.0.1` because `mysql_async` 0.37 has no separate TLS server-name override. Postgres verifies against the real remote host name (`P3b`).
  - The release binary was not launched separately for `P3b` (`P3b`; the live SSH suite passed in Linux CI on PR #6).

MVP fixes, 2026-12-13 (`mvp-fixes` branch, Windows 11, Postgres 17.12 and MariaDB 11.8.10 in Podman):

- No row matched: `SqlDriver::apply` fails with `SqlError::NoRow { statement }` when an `UPDATE` or `DELETE` changes no row, and rolls back every statement. MariaDB counts matched rows (`CLIENT_FOUND_ROWS`), so an update that sets a value the row already has still counts. Review & apply says "Nothing was changed: the transaction rolled back. Row id = 3 no longer exists or was changed.", draws that change's card red with "No row matched: it no longer exists or was changed.", and keeps every edit. With "Run as one transaction" off, the message starts "Applied k of n changes, then stopped." The conformance suite and a window test on each store cover it; with the driver change reverted, both window tests fail.
- Pending edits on close: closing a tab, disconnecting, or closing the window with pending edits asks first ("Discard 1 change to fixes_demo?", Cancel and "Discard and close" or "Discard and disconnect"). With nothing pending each closes at once. The window uses GPUI's `on_window_should_close`. A Postgres window test covers the tab, the disconnect and the window.
- TLS: `TlsMode::VerifyFull` (`verify-full` in the file, "Verify" in the dialog) checks the certificate chain and the host name. It trusts the system's roots (`rustls-native-certs`), or only the PEM file in the optional `ca_file`, like `sslrootcert`. Postgres sends `sslmode=require` and verifies with rustls' WebPKI verifier. MariaDB passes the roots to `mysql_async` with its built-in roots off. A failed check reads "the server's certificate is not signed by a trusted authority". The live suite checks, on both stores, that Verify fails against the dev self-signed certificate, Required still connects, and a missing CA file gives a clear error. On Postgres it also reads the server certificate through `pg_read_file`: as the CA file it connects by `localhost` and fails by `127.0.0.1`, the name the certificate lacks. The MariaDB certificate lives only in the server's memory, so Verify with a trusted CA has not connected there.
- Labels: five outside the table browser took the foreground color: the store-error heading, the status bar's connection text and version, the dialog's SSH warning and its test result. Each now sets its own color.
- Real app: the release build on a temporary `KRUST_CONFIG_DIR`, with the password written by `cmdkey`, against a scratch table `fixes_demo`. It asked before closing a tab and before closing the window with an edit pending. After `psql` deleted the edited row, Apply failed with the row named and the edit kept. Verify failed with the certificate message, and Required connected. A broken `connections.json` showed the red heading. The table, the keychain entry and the config folders were removed afterward. Screenshots: `docs/screens/fixes-close-tab.png`, `fixes-close-window.png`, `fixes-row-gone.png`, `fixes-verify.png`, `fixes-verify-required.png`, `fixes-label-colors.png`, `fixes-store-error.png`.
- Automation: posted messages and `PrintWindow`, as in `P6`. `PrintWindow` from a PowerShell that has not yet called UI Automation runs without DPI awareness and crops the window; a UI Automation call first avoids it. Plain `cargo test --workspace` once failed to link with `LNK1102: out of memory`, linking many GPUI test binaries at once; `-j 2` passed.

## Pull requests

### Landing order and dependencies

| PR | Waits for |
| --- | --- |
| `S0` GPUI spike (throwaway) | nothing |
| `P0` project skeleton and test stores | `S0` |
| `P1` core types and Postgres | `P0` |
| `P2` MariaDB | `P1` |
| `P3` connections and app shell | `P1` |
| `P3b` SSH tunnels | `P3` |
| `P3c` splits, pop-out windows, activity tray | `P3`, `P2`, `P8` |
| `P4` table browser | `P3` |
| `P5` SQL editor | `P3` |
| `P6` row editing | `P4` |
| `P7` dump and restore | `P2`, `P3` |
| `P8` Redis | `P3` |
| `P9` S3 | `P3` |
| `P10` packaging | all |
| `F1` 0.1.0 bug fixes (merged, PR #16) | nothing; land first |
| `F1b` Redis non-UTF-8 key names (merged, PR #20) | `F1` |
| `F2` connection dialog (done in `F1`) | nothing |
| `F3` value editor dialog with JSON | `F1` |
| `F4a` database filter (merged, PR #21) | nothing |
| `F4b` right-click menus | nothing |
| `F4c` quick open (merged, PR #24) | nothing |
| `F4c` palette actions | `F4c` |
| `F4d` settings dialog (merged, PR #19) | nothing |
| `F5` key column colors and foreign keys (merged, PR #23) | nothing |
| `F5b` key column colors on cell values | `F5` |
| `F6` 0.2.0 table browser UX and refresh shortcut | nothing |
| `F7` grid copy, multi-cell selection, and paste | `P6` |
| `F8` SQL editor focused database/schema and catalog filtering | `F4a`, `P5` |
| `F9` SQL editor autocomplete and writing ergonomics | `F8` |
| `F10` auto-reconnect on dropped SQL connections | `P5` |
| `P11` table management | `F5` |
| `P12` workspace persistence (merged, PR #39) | nothing |
| `F11` foreign key peek and picker | `F5`, `P6` |
| `F12` filter bar: column search, mixed AND/OR, layout | nothing |

- After `P3` lands, `P3b`, `P4`, `P5`, `P8`, and `P9` are independent. They touch disjoint folders: `core/src/ssh`, `core/src/sql/browse`, `core/src/sql/query`, `core/src/redis`, `core/src/s3`, and the matching `app/src/<feature>` folders.
- `P6` waits for `P4`, because it edits rows in the grid that `P4` builds.
- The operator reviews these PRs before merge, because each one changes an interaction: `S0`, `P3`, `P4`, `P5`, `P6`, `P8`, and `P9`.

### S0: GPUI spike (throwaway)

- [x] Depends on: nothing.
- [x] Files: `spikes/s0/` only. Nothing in this folder ships.
- [x] Change: one GPUI window with a `Dock` layout. The left panel has a `Tree` of tables. The center has a `DataTable` that pages through a 1,000,000-row Postgres table, 500 rows per request, plus one editable cell. The bottom has an `Editor` with SQL highlighting and a `CompletionProvider` that suggests table names. Database calls run on tokio and return to GPUI tasks. Built with resizable panels instead of `Dock` (S0 findings).
- [x] Pass: the spike builds and runs on Windows. Scrolling to row 900,000 shows the right rows. A double-click opens an input in a cell, and Enter writes the value to Postgres. Typing `SELECT * FROM b` suggests `big_table`. The spike proved the scroll and the Postgres write; the double-click editor and the completion popup were proven later by the `P6` and `P5` window tests.
- [x] Measure: build time, idle memory, memory after the scroll, and frame time while scrolling.
- [x] Fail: if the cell edit or the scroll fails and no fix appears within the spike, switch to the Tauri 2 and React fallback. Record the reason in this plan. Not triggered: both passed.
- [x] Result: the operator sees the spike run and confirms GPUI, the layout, and the density.

S0 findings, 2026-12-12 (Windows 11, Postgres 17 in Podman on port 55432):

- Toolchain: `gpui-kit` 0.13.0 pulls in `gpui-pre` 0.3.16, which uses the `trim_prefix_suffix` library feature. That feature is unstable on rustc 1.97.1, so the spike pins rustc 1.100.1 in `rust-toolchain.toml`. The real workspace needs the same pin. Depend on `gpui-kit` alone: it re-exports GPUI. Adding the `gpui` crate as well pulls in a second, incompatible copy.
- Layout: the spike uses `h_resizable` and `v_resizable` instead of `Dock`. Resizable panels cover the shell in the design. `DockArea` can wait until tabs and splits are built (`P3`).
- Paging: `TableDelegate::visible_rows_changed` starts one task per missing 500-row page, plus half a page of lookahead in each direction. The query is `WHERE id BETWEEN ...` and runs on a global tokio runtime; the GPUI task awaits the tokio `JoinHandle`. Rows that have not loaded show `…`.
- Build: cold debug build about 5 min, cold release build 8 min 43 s, incremental build 15–20 s. Binary size: debug 75 MB, release 41.5 MB (not stripped).
- Memory (release): 70 MB working set and 33 MB private at idle. After going to row 900,000 and the scroll benchmark: 78 MB working set and 41 MB private.
- Frame time (release): over 600 frames, the benchmark jumps 40 rows per frame, which crosses a page about every 12 frames. p50 13.3 ms, p95 22.1 ms, p99 26.2 ms, max 57.8 ms.
- Go to row 900,000: pass. The visible ids start at 899,999 and 900,000 (`KRUST_AUTO=1` log).
- Postgres write path: pass. `save_note` for row 900,000 ran `UPDATE` and the row now reads `s0 auto edit` in `psql`.
- Not yet checked by hand: the double-click editor plus Enter in the window, the `big_table` completion popup, and the operator's look at layout and density.
- Operator decision (2026-12-12): continue to `P0` with the planned design (virtual scroll). These numbers come from the dev machine; the operator's work laptop is slower. The operator tests the finished app there. If it is too heavy, the fallback is classic pagination (Beekeeper Studio style: prev/next, page size, one page in memory).
- GPUI gotcha: `Window::request_animation_frame` panics outside a draw. Call it from `render`.

### P0: project skeleton and test stores

- [x] Depends on: `S0`.
- [x] Files: `Cargo.toml` (workspace), `rust-toolchain.toml`, `core/`, `app/`, `dev/compose.yaml`, `dev/bastion/`, `dev/seed/`, `dev/check.sh`, `dev/perf.ps1`, `.github/workflows/ci.yml`.
- [x] Change: a GPUI app that opens a window with the gpui-kit theme and shows the version from `core`. The compose file starts Postgres 17, MariaDB 11, Redis 7, MinIO, an SSH bastion, and `pg_private` on a network that only the bastion can reach. Seed files create `type_matrix` (one column per common type, including `NULL`, max `bigint`, `numeric(38,10)`, `bytea` or `blob`, `json`, arrays on Postgres, time zones) and `big_table` (1,000,000 rows).
- [x] Result: `cargo run -p app` shows the window. `podman compose -f dev/compose.yaml up` starts every store with seed data.
- [x] Unit: `cargo test` and `cargo clippy` pass in CI on Windows and Linux (PR #1 and PR #6).
- [x] Live: a `gpui_kit::test` window test renders the main view and reads the version text.
- [x] Perf: record the release binary size, cold start time, and idle memory. These numbers are the baseline for later PRs.

P0 findings, 2026-12-12 (Windows 11, 12 logical cores, Podman 5.8.2 machine with 2 GB):

- Crates: the `core/` package is named `krust-core`, because a package named `core` collides with Rust's built-in `core` crate. The `app/` package builds the binary `krust`. The root workspace excludes `spikes/`.
- Window test: `app/tests/main_window.rs` opens the window through `app::open_main_window`, the function `main` calls. It reads painted text with `gpui_kit::base::test_support::texts`, which is `#[doc(hidden)]`. Text shows up there only when a component such as `Label` paints it; a plain string child does not. When the view stops showing the version, the test fails. GPUI's test window does not record the title from `WindowOptions`, so the title is checked by launching the real app.
- Lockfile: `Cargo.lock` started from the `S0` lock, so the GPUI crate family keeps the versions that `S0` proved. The `test-support` feature adds `proptest` 1.12. A stale local index cache hid that version until the cache file was deleted.
- Compose: `podman compose` runs the `docker-compose` 5.1.3 found on `PATH` as its provider. No fallback script is needed. Windows paths in bind mounts work. A fresh `up -d --build --wait` seeds everything in about 22 s. `dev/check.sh` checks every store: 14 checks, all pass.
- Ports: Postgres 15432, MariaDB 13306, Redis 16379, MinIO 19000 (console 19001), bastion 12222, all on 127.0.0.1. The first choice, 53306, was inside a Windows excluded port range. Hyper-V reserves random ranges above 49152, so the stack stays below it.
- Logins (local dev values): Postgres and `pg_private` `krust` / `krust-dev`, database `krust`. MariaDB `krust` / `krust-dev`, database `krust`, root password `krust-dev-root`. Redis password `krust-dev`. MinIO `krust` / `krust-dev`. Bastion `krust` / `krust-dev`.
- MinIO: Docker Hub and Quay no longer serve MinIO images, so compose uses `cgr.dev/chainguard/minio:latest` (MinIO RELEASE.2026-12-10).
- Bastion: an Alpine image built from `dev/bastion/Dockerfile`, with password login and TCP forwarding on. A one-off test forwarded a local port through the bastion to `pg_private:5432` with a temporary key, and Postgres answered. A container on the public network cannot reach `pg_private`.
- Seeds: `type_matrix` has three rows: ordinary values, edge values, and all `NULL`. Both `big_table` seeds hold the same deterministic rows. Postgres prints some seed literals in another form: `'-3 years 2 mons'` reads back as `-2 years -10 mons`, and `char(8)` pads with spaces. The `P1` conformance suite must expect the server's text, not the literal.
- Build: cold debug build 6 min 18 s, cold release build 8 min 38 s, incremental build 11–13 s. The `test-support` feature builds the GPUI crates a second time, about 2 min 15 s cold.
- Binary size: release `krust.exe` 20.5 MB (21,504,512 bytes, not stripped), debug 58.1 MB.
- Time to window (release): from `Start-Process` to a visible window titled `krust`, median 758 ms over 11 runs, range 689–999 ms. The first launch of a newly built binary took 1,784 ms. `dev/perf.ps1` reruns the measurement. Not profiled, so the limiter is unknown. One debug run took 906 ms, which suggests the time goes to OS and GPU setup, not to krust code (a guess).
- Idle memory (release, 5 s after the window appears): working set median 51.2 MB (40.9–51.5), private 26.2 MB (26.0–26.3), over the same 11 runs. The first launch of a newly built binary used 85.1 MB working set and 43.7 MB private.
- Every run exited cleanly when its window closed. Other apps held the CPU at about 40–50 % during the runs.

### P1: core types and Postgres driver

- [x] Depends on: `P0`.
- [x] Files: `core/src/model/`, `core/src/sql/mod.rs`, `core/src/sql/dialect.rs`, `core/src/sql/postgres/`, `core/tests/sql_conformance.rs`. Also `dev/compose.yaml` (TLS on the dev Postgres) and `.github/workflows/ci.yml` (the live suite on Linux).
- [x] Change: the shapes in "Core data shapes", plus a Postgres driver. The driver connects with TLS options, lists schemas, tables, views, columns, keys, and indexes, and runs a statement into a result set.
- [x] First gate: prove the text cell model on Postgres. The planned method prepares the statement to read column type OIDs, then runs it through the simple query protocol to read text values. Multi-statement scripts skip the prepare step and get `ColumnKind::Other`. If this method fails the `type_matrix` round trip, switch to decoding binary values by OID and record the reason in the PR.
- [x] Result: the conformance suite reads every `type_matrix` value back as the server's text, which differs from the seed literal where Postgres rewrites it (see the `P0` findings).
- [x] Unit: the filter compiler and identifier quoting have table tests that include injection strings.
- [x] Live: the conformance suite runs against the compose Postgres in CI (passed on PR #1 and PR #6).
- [x] Perf: time to first page of `big_table` with `LIMIT 500`.

P1 findings, 2026-12-12 (Windows 11, 12 logical cores, Postgres 17.12 in Podman, CPU about 33 % busy with other apps):

- Text cells: the planned method passes. `SqlDriver::execute` prepares the statement to read the column types, then runs it through the simple query protocol. All 72 `type_matrix` cells read back as `psql` prints them, with `TimeZone` set to UTC. No binary decoding was needed.
- Deviation for table pages: the simple query protocol cannot bind parameters, and tokio-postgres always asks for binary results in the extended protocol. `SqlDriver::browse` therefore selects each column as `CASE WHEN c IS NULL THEN NULL ELSE format('%s', c) END`. `format` calls the type's output function, so the text is the same as from the simple query protocol. The suite checks that both paths return the same 72 cells. A cast to `text` does not work: it prints `true` instead of `t`, drops the padding of `char(8)`, and prints `192.168.1.10/32` for an `inet` value.
- Parameters travel in text format with the type left to the server, so the server parses each filter or edit value with the column type's input function, as it would parse a literal. A bad value returns the server's error.
- Postgres runs the select list for every row that `OFFSET` skips. At `OFFSET 900000` the `format` calls took the page from 0.14 s to 1.16 s of server time. The browse query cuts the page in a subquery first, then formats only its 500 rows.
- A failed prepare aborts an open transaction. SQL with a `;` before its end skips the prepare step, and its columns get `ColumnKind::Other`. A single statement that fails to prepare returns the prepare error, which is the server's own error for that statement.
- Perf (release build, warm cache, each number the median of 21 runs, three test runs): opening `big_table` (`describe`, then the first `browse` page of 500 rows) takes 7.7 ms, with run medians from 6.8 to 9.3 ms. The `browse` call alone takes 2.4 ms (2.1–2.8 ms). Server execution of the page query is 0.8 ms (`EXPLAIN ANALYZE`), and a `SELECT 1` through `execute` (two round trips) takes 0.7–1.5 ms, so round trips through the Podman port forward bound both calls. `describe` sends four catalog queries, which is eight round trips. A page at `OFFSET 900000` takes 81–84 ms, bound by the server walking 900,500 index entries. Rerun with `KRUST_LIVE=1 cargo test -p krust-core --release --test sql_conformance first_page -- --nocapture`.
- TLS: rustls with the ring provider, which the workspace already builds. The aws-lc-rs provider needs CMake and NASM on Windows. `Disable`, `Prefer`, and `Require` behave as in `libpq`, and no mode checks the server certificate. A `verify-full` mode is not built (built later in `mvp-fixes`). The dev Postgres now runs with `ssl=on` and the image's self-signed certificate, and the suite checks `pg_stat_ssl` for each mode.
- Secrets: `ConnectionConfig` has no secret fields, so serializing a connection cannot write a password. A password travels as a `Secret`, which has no `Serialize` impl and hides its value in `Debug`, and `PgDriver::connect` takes it as a separate argument.
- Sessions: one `PgDriver` holds one connection. Calls run one at a time behind a mutex, and `apply` holds it for its whole transaction. Session state such as `SET` or a `BEGIN` sent through `execute` applies to every later call, so `P5` should open its own driver for the SQL editor. `cancel` stops whatever runs on the session. A cancelled `SELECT pg_sleep(30)` returns `SqlError::Canceled`, and the suite checks that it ends within 2 seconds.
- `SqlDriver` uses `async-trait`, so `P3` can hold an `Arc<dyn SqlDriver>`. `Dialect::MariaDb` has quoting, placeholders, filters, browse, and change sets with unit tests, but nothing has run against MariaDB yet.
- Not in `P1`: SSH tunnels (`PgDriver::connect` ignores `config.ssh`), exact row counts, and flags for generated or identity columns.

### P2: MariaDB driver

- [x] Depends on: `P1`.
- [x] Files: `core/src/sql/mariadb/`, `core/tests/sql_conformance.rs` (adds the MariaDB case). Also `core/src/sql/dialect.rs` (the MariaDB select list and `LIKE`), `core/src/connections/session.rs` (MariaDB sessions), `app/src/connections/dialog.rs`, `app/src/shell/` (the tree opens the connection's database), `app/src/table_browser/grid.rs`, the window tests with their store-aware helpers in `app/tests/common/mod.rs`, and `.github/workflows/ci.yml` (the compose MariaDB in the live job).
- [x] Change: a `SqlDriver` for MariaDB. The conformance suite runs one set of tests against both drivers.
- [x] Result: the shared suite passes on both databases.
- [x] Unit and live: the conformance suite against the compose MariaDB (passes locally and in Linux CI on PR #6).
- [x] Perf: the same first-page metric as `P1`.

P2 findings, 2026-12-13 (Windows 11, 12 logical cores, MariaDB 11.8.10 and Postgres 17.12 in Podman):

- Text cells: `execute` runs the statement through the text protocol (`query_iter`), so every value arrives as the server's own text. `browse` binds parameters, which needs the binary protocol, so it selects each column as `CAST(col AS CHAR)` and gets text there too. A `BINARY`, `VARBINARY` or `BLOB` column is selected raw and becomes `Cell::Bytes`. The cast has no alias, so `ORDER BY` still sorts by the column. All 75 `type_matrix` cells read back as the `mariadb` client prints them, with `time_zone` set to UTC, and the suite checks that both paths return the same cells. Rejected: decoding binary values in Rust, because `FLOAT` text and the fraction digits of `TIME` and `DATETIME` would have to copy the server's own formatting; and SQL-level `PREPARE` with user variables, which costs extra round trips. A `browse` without parameters goes through the text protocol in one round trip.
- Warnings: MariaDB answers a bad value such as `c_int = 'abc'` with warning 1292 ("Truncated incorrect DECIMAL value") and runs on. `browse`, `count` and `estimate` with parameters, and each `apply` statement, read the statement's warning count and fail on the first warning or error from `SHOW WARNINGS`; notes pass. The failed `apply` rolls back. One gap: `id = 'abc'` on a primary key gives no warning at all ("Impossible WHERE noticed after reading const tables"), only no rows. 11.8 compares an integer column with a string parameter as `DECIMAL`, so `c_bigint = 9223372036854775806` finds no row. MySQL 8 may compare such values as doubles; not tested.
- `EXPLAIN` plans `c_int = 'abc'` without a warning, so the estimate came back while the page read failed. The release app then showed "Rows 1–3 of about 3" with three loading rows under the error. The grid now drops an estimate when a read fails, on both stores.
- Errors: `ServerError.code` holds the MariaDB error number (`1062`, `1054`, `1045`, `1292`), not the SQLSTATE. MariaDB sends no error position.
- `LIKE`: the filter compiles to `CAST(col AS CHAR) LIKE ?`. The connection collation `utf8mb4_uca1400_ai_ci` ignores case, but `JSON` columns are `utf8mb4_bin`, where a plain `LIKE` is case-sensitive; the cast puts them in the connection collation.
- Cancel: `KILL QUERY <id>` on a second connection, opened with the session's options and closed after. The killed statement returns error 1317, which becomes `SqlError::Canceled`. A `SELECT SLEEP(30)` ends within 2 seconds.
- Connection: `mysql_async` 0.37 with rustls and the ring provider, and pure-Rust compression, so no CMake or NASM. `Disable`, `Prefer` and `Require` behave as on Postgres; `Prefer` falls back to plain when the server offers no TLS. No mode checks the server certificate (Verify came later in `mvp-fixes`). The dev MariaDB has TLS on with its generated certificate, and the suite checks `Ssl_cipher` for each mode. `CLIENT_FOUND_ROWS` is set, so an `UPDATE` that sets a value it already had counts the row, as Postgres does.
- Catalog: `information_schema`, without the system schemas. `COLUMN_TYPE` is the type the grid shows (`bigint(20)`, `varchar(40)`). A nullable column without a default reports the text `NULL`, which becomes no default. `AUTO_INCREMENT` has no default in the catalog, so `describe` reports the default `auto_increment`; without it the add-row editor opened on `id`. `JSON` is `LONGTEXT` with a check, so its kind is Text. `BOOLEAN` is `tinyint(1)`, kind Integer. `uuid` and `inet6` arrive as text on the wire.
- Estimates: `rows` from `EXPLAIN`. MariaDB keeps no histograms by default, so a filtered estimate equals the full scan: `status = paid` estimates 993,685 rows where Postgres estimates about 250,000. The unfiltered estimate is 993,685 for 1,000,000 rows.
- Sort: MariaDB puts `NULL` first in ascending order, Postgres last. The grid shows each server's order.
- Perf (release build, warm cache, medians, one test run): opening `big_table` (`describe`, then the first `browse` page of 500 rows) takes 5.1 ms over 21 runs (3.8–7.9 ms); Postgres took 12.9 ms in the same run. `describe` sends three catalog queries (3.3 ms) and `browse` takes 1.9 ms. A `SELECT 1` takes 0.55 ms, one round trip. Deep pages are slower than on Postgres: a key-order page at row 100,000 takes 42 ms, at 500,000 203 ms, and at 900,000 359 ms (Postgres 103 ms), over 11 runs each. The cost is InnoDB reading full rows as `OFFSET` skips them, not the casts: the same page without `CAST` takes as long, and selecting only `id` at that offset takes about 0.12 s. A deferred join (cut the page on the key in a subquery, then join for the columns) should bring it near that; not built. Sorted by `total` at row 900,000: 1.28 s (Postgres 0.77 s). Search for `user99999@`: 1.28 s. Exact count: 109 ms. Rerun with `KRUST_LIVE=1 cargo test -p krust-core --release --test sql_conformance -- --nocapture first_page table_browser_reads`.
- Window tests (`KRUST_LIVE=1`): most `table_browser` and `row_editing` checks now run on both stores, 13 and 8 tests in all: `type_matrix` values, scroll to row 900,000, sort, filter from the menus, quick search, a bad filter value, `NULL` apart from empty text, insert, update and delete in one apply (DoD step 3) and a failing apply. Each MariaDB edit test creates its own table in `krust` and drops it. The Production and read-only tests and Ctrl C stay on Postgres. A window test creates, tests, saves and opens a MariaDB connection from the dialog.
- Real app: the release build on a temporary `KRUST_CONFIG_DIR`, with the password written to Credential Manager by `cmdkey`, against the dev MariaDB. It connected ("MariaDB 11.8.10 · local-maria"), opened `big_table`, jumped to row 934,551 from the scroll bar (page 470 ms), and counted 1,000,000 rows. In `type_matrix` it filtered `c_int > 0` to 2 rows, sorted by `c_bigint` descending, and showed the server's error for `c_int = abc`. On a scratch table `p2_demo` it changed a status, set a note to `NULL` from the cell menu, added a row with only a name (the editor opened on `name`, `id` showed `DEFAULT`), marked a row for delete, and applied the four changes in one transaction. The `mariadb` client showed all four, with the note a real `NULL` and the new row's `id` 5 from `AUTO_INCREMENT`. The table, the keychain entry and the config folder were removed afterward. Not repeated in the real app: quick search and creating the connection in the dialog (both pass in window tests). Screenshots: `docs/screens/p2-big-table.png`, `p2-type-matrix-filtered-sorted.png`, `p2-error.png`, `p2-pending-edits.png`, `p2-review-apply.png`.
- Automation: posted messages and `PrintWindow` again, as in `P6`. A posted `WM_LBUTTONDBLCLK` did not open the cell editor; a click and a posted Enter did.
- Open items:
  - Deep pages in key order pass 150 ms only to about row 350,000 (see Perf).
  - A filter value is checked by the server only where the server warns. `id = 'abc'` on a key reads as a key no row has.
  - Filters escape `%` and `_` with a backslash, the default `LIKE` escape. With `NO_BACKSLASH_ESCAPES` in the server's `sql_mode` that may not hold. Not tested.
  - A `BLOB` edit stores the typed text's bytes, as `bytea` edits do on Postgres.
  - MySQL 8 has not run. The driver names a MySQL server "MySQL 8.0.36", and `EXPLAIN`'s `filtered` column is used when present.

### P3: connections and app shell

- [x] Depends on: `P1`.
- [x] UI: "Shell", "Production connections" and "Connection dialog" in the UI spec, MVP scope. The Production flag lives in the connection config. "Activity tray" moved to `P3c`.
- [x] Files: `core/src/connections/`, `app/src/shell/`, `app/src/connections/`. Also `app/src/sessions.rs`, `app/src/theme.rs` and `app/src/krust-theme.json`.
- [x] Change: create, edit, test, delete, and open connections. The dialog offers all four store types, and only Postgres tests and opens (see "MVP"). Passwords go to the keychain. Other fields go to a JSON file in the app config folder. The shell uses `h_resizable`, as `S0` decided.
- [x] Result: the user saves a connection, restarts the app, and reconnects without typing the password again.
- [x] Unit: config parsing rejects bad files with a clear error and does not crash.
- [x] Live: a window test creates a Postgres connection, reloads the store from disk, and reconnects. A scan of the config file finds no password.

P3 findings, 2026-12-12 (Windows 11, Postgres 17.12 in Podman):

- Store: `connections.json` lives in `dirs::config_dir()/krust` (`%APPDATA%\krust` on Windows). `KRUST_CONFIG_DIR` overrides the folder. The file is `{ "version": 1, "connections": [...] }`. A save writes `connections.json.tmp`, syncs it, then renames it over the file. A file that does not parse (bad JSON, another version, an unknown store kind, a port over 65535, duplicate ids) gives "could not read {path}: {reason}". The sidebar shows that error, the app refuses to save over the file, and the file stays as it was.
- Secrets: `keyring` 3.6.3, with Windows Credential Manager, the macOS keychain, or the Linux Secret Service. Service `krust`, account `{connection id}:password`. A round trip through the real Credential Manager passes with `KRUST_KEYCHAIN=1`. The macOS and Linux backends have not run. A save writes the keychain first and the file second. A delete removes the file entry first and the keychain entry second.
- Not yet: MariaDB, Redis and S3 get "Coming soon" from `krust_core::connections::connect`. With the SSH switch on, the dialog refuses Test and Save with "Coming in a later version: SSH tunnels". `connect` also refuses a config that has `ssh` set, instead of connecting directly (`P3b`).
- Deferred to `P3c`: splits, `Dock`, pop-out windows, per-window layouts, the tab menu, and the activity tray. Also deferred: the `Ctrl K` palette, the icon "More…" search, and side inspectors. The MVP has one tab strip.
- Sessions: the `app::sessions::Sessions` entity holds one state per connection (`Connecting`, `Open`, `Failed`), and `Sessions::sql(id)` hands out the shared `Arc<dyn SqlDriver>`. The app does not connect at startup: the active connection shows "Not connected" with a Connect button, and a click on a rail item connects it.
- `P4` extension point: `app::shell::tabs::{TabTarget, Tab, tab_body}`. `TabTarget::Table { connection, table }` is the tab key, so opening the same table twice focuses its tab. `tab_body` turns a target into the tab's `AnyView`. `P4` replaces `ColumnsTab` (`app/src/shell/columns_tab.rs`, the column list from `describe`) in the `Table` arm. A new kind of tab adds a `TabTarget` variant and an arm.
- Fonts: Geist is not installed on this machine, so the UI uses the gpui-kit default font. JetBrains Mono shows column types when it is installed. Bundling both fonts is `P10` work.
- Real app: a connection created through the dialog passed Test ("Connected · PostgreSQL 17.12 · 176 ms"), and the tree listed `big_table` and `type_matrix`. `type_matrix` opened with 24 columns. After a restart the connection was in the rail, and Connect opened it with the keychain password. Screenshots: `docs/screens/p3-shell.png`, `docs/screens/p3-connection-dialog.png`. The Troupe computer-use session was not available, so a PowerShell script drove the window through Windows UI Automation.
- gpui-kit and GPUI gotchas:
  - A closed dialog view is released before its queued events arrive, unless something else holds it. The real app hid this behind the close animation; window tests with reduced motion lost the Saved event. The shell now keeps the last dialog entity.
  - The test scheduler fails a test when a tokio thread wakes a GPUI task ("Your test is not deterministic"). Window tests call `cx.executor().allow_parking()`.
  - A flex child with `overflow_y_scroll` still grows to its widest content. The dialog form needs `min_w_0`, or its right column falls outside the dialog. A window test caught this.
  - Under the `test-support` feature, `.test_support()` changes an element's type, so helpers that use it return `AnyElement`.
  - `texts()` sees `Label` text only, not plain strings in a `div`.
  - A real window exposes AccessKit to Windows UI Automation. Buttons support Invoke, inputs support Value (the masked password field does not), and tree items support SelectionItem, where Select acts as a click. A rail item with role `Tab` supports SelectionItem, but Select does not click it.
- Not checked: the CI run.

### P3b: SSH tunnels

- [x] Depends on: `P3`.
- [x] Files: `core/src/ssh/`, `app/src/connections/ssh_form.rs`. Also `app/src/connections/host_key.rs`, `app/src/connections/dialog.rs`, `app/src/connections/form.rs`, `app/src/sessions.rs`, `app/src/shell/mod.rs`, `core/src/connections/`, `core/src/sql/{postgres,mariadb}/`, `core/tests/ssh_tunnel.rs`, `app/tests/ssh_tunnels.rs`, and `.github/workflows/ci.yml`.
- [x] Change: an optional tunnel on every connection. Auth by password, key file with passphrase, or SSH agent. The app checks the host key against `known_hosts` and asks the user to trust an unknown key. One tunnel per open connection, closed with the session.
- [x] Result: the user connects to `pg_private` through the bastion.
- [x] Unit: the host key check rejects a changed key.
- [x] Live: definition of done step 8.

P3b findings, 2026-12-13 (Windows 11, Alpine `sshd` bastion on port 12222, Postgres 17.12 `pg_private` and MariaDB 11.8.10 in Podman):

- SSH library: `russh` 0.66.1 with `default-features = false` and the `ring` feature (plus AES/DH/ECDH/ML-KEM/RSA/ECDSA/ML-DSA/key-encryption/hash-sha1/flate2), keeping `aws-lc-rs` out so Windows builds need no CMake or NASM. All `russh` types stay inside `core/src/ssh/`.
- Host key verification: `core/src/ssh/known_hosts.rs` parses OpenSSH `known_hosts` files (plain `host`, `[host]:port`, comma-separated patterns, negated patterns, wildcards, hashed `|1|...` HMAC-SHA1 entries, `@revoked`, CRLF, and tabs). `Tunnel::open` orders `Preferred::key` with algorithms already recorded for `(host, port)` first, so multi-key servers like Alpine's `sshd` negotiate the recorded key type. Host key checks run during key exchange before any credentials are sent.
- Unknown host key flow: instead of blocking inside the SSH handshake while waiting for UI input (where `sshd` `LoginGraceTime` can drop the socket), `connect` returns `ConnectError::Ssh(SshError::UnknownHostKey(HostKey))`. In `ConnectionDialog` ("Test connection") an inline warning panel shows the algorithm, SHA-256 fingerprint, and `known_hosts` path with Cancel and "Trust and test". In `Shell` ("Connect" / "Save and connect") a modal dialog (`host_key::confirm`) offers Cancel and "Trust and connect", while `SessionState::TrustHostKey` keeps a "Review host key" fallback in the sidebar. Trust appends the entry to `known_hosts` and retries `connect`. Changed and revoked host keys fail immediately with no trust option. `KRUST_KNOWN_HOSTS` overrides `~/.ssh/known_hosts`, and window tests isolate `known_hosts` per temp folder through `AppState::with_known_hosts`.
- Secrets and lifetime: SSH passwords and key passphrases live in `{id}:ssh_secret` in the `SecretStore`, never in `connections.json` or `SshDraft`. Saving a connection with SSH turned off or set to `SshAuth::Agent` automatically clears `{id}:ssh_secret`, and deleting a connection removes both `{id}:password` and `{id}:ssh_secret`. Switching between Password and Key file in the edit dialog clears the saved secret unless replaced, instead of reusing a password as a key passphrase. `Connected` holds `Option<Arc<Tunnel>>`; dropping `Connected` (on disconnect or after Test) signals the accept loop to close the loopback listener, abort active forwarding tasks, and disconnect SSH.
- TLS over SSH: `PgDriver::connect_via` wraps `WebPkiServerVerifier` in `TargetHostVerifier` when `TlsMode::VerifyFull` runs over a tunnel so the server certificate is verified against `config.host` instead of `127.0.0.1`. `MariaDbDriver::connect_via` dials the local tunnel port directly; `mysql_async` 0.37 has no separate TLS server-name override, so MariaDB `VerifyFull` over SSH still checks `127.0.0.1`.
- Verification: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the full workspace test suite (`cargo test --workspace -j 2` both non-live and with `KRUST_LIVE=1`: 158 tests, 0 failures) pass. Unit tests cover `known_hosts` (unknown, trusted, changed, revoked, hashed, CRLF, trust append), encrypted key passphrase detection, SSH secret keychain lifecycle, `SshDraft` validation, bundled icon presence (`shield-alert`), and an in-process `russh::server` test covering unknown host key -> trust -> password auth -> TCP forwarding -> drop teardown -> encrypted key-file auth -> changed host key rejection. Live tests (`core/tests/ssh_tunnel.rs` and `app/tests/ssh_tunnels.rs`) prove DoD step 8 against `bastion` -> `pg_private` (browsing `type_matrix` in the real GPUI window) plus `bastion` -> `mariadb` and changed-key rejection in the shell.
- Open items:
  - SSH agent auth (`SshAuth::Agent`) is implemented for Windows (`SSH_AUTH_SOCK`, `\\.\pipe\openssh-ssh-agent`, Pageant) and Unix (`SSH_AUTH_SOCK`) but has not run against a live agent.
  - MariaDB `TlsMode::VerifyFull` over an SSH tunnel verifies against `127.0.0.1` instead of the remote host name.
  - CI now starts `bastion` and `pg_private` on Linux, but that workflow run has not executed yet.
  - The release binary was not launched separately for screenshots on `P3b`.

### P3c: splits, pop-out windows and activity tray

- [x] Depends on: `P3`, and `P2` and `P8` for the live test.
- [x] UI: the splits, tab menu and pop-out parts of "Shell" in the UI spec. The "Activity tray" was built with `P9`.
- [x] Change: many connections at once. Tabs from any connection share the panes, so a MariaDB table, a Redis key and an S3 folder can sit side by side. A tab can move to its own window, by drag or by "Move to new window". Open connections, pools, and SSH tunnels live at the app level, so every window shares them. Each window saves its own layout.
- [ ] Change: a pane can move to its own window with all its tabs, as the operator decided for tabs and panes. Needs design: the approved screens show no control for it. Until then its tabs move one at a time.
- [x] Live: a window test opens a MariaDB tab and a Redis tab in two panes, moves the Redis tab to a new window, and both windows keep working on one shared connection each (`windows::a_redis_tab_moves_to_a_new_window_and_both_windows_keep_working`).

#### P3c findings, 2026-12-30

Built on `wip/splits` from `main` at `101f3dc`, on a headless Linux VM with the dev databases in Docker.

- **Can a live view move to another window?** Yes, so a move carries the view itself and rebuilds nothing. A throwaway window test ran it before the design settled.
  - GPUI 0.3.16 keeps the current window of each entity: the last window that read it while drawing. `subscribe_in`, `observe_in`, `defer_in` and `update_in` all run there, also inside a task that `spawn_in` started in the old window. A running query ended in the new window, and typing, undo and a second run worked there after the old window was gone.
  - A view that moves behind another tab is not drawn. With the old window closed, its running query then reported to nobody and the tab stayed on "Running…". Reading the view once while the new window draws fixes that (`TabBody::claim`). At first it read only the outer views of a table tab; see "Findings of the three features together".
  - Focus and blur listeners do stay with the window they were made in, and gpui-kit inputs make theirs when they are created. Measured in a moved view: an input gets no focus or blur event, and its caret timer keeps running after it loses the keyboard (10 repaints in 5 s, 0 before the move). From the gpui-kit source, an input reached with Tab then shows no caret until a click. No krust code depends on those events in a long-lived input. gpui-kit has no public call to fix it.
- **Data shape**:
  - `krust_core::layout::Layout<T>` is a pure tree of panes and splits. It alone owns the tab order, each pane's shown tab, the pins, the sizes and the focused pane. `Shell` renders it and has no `tabs` or `active_tab` any more.
  - Not gpui-kit's `Dock`: it holds the panels as entities of its own, knows no pinned tabs and no tabs that wait for a connection, and saves sizes in pixels. Not its resizable group either, which keeps a second copy of the sizes. The dividers use its handle, and the tree keeps the shares.
  - A tab whose connection is closed keeps its place in the tree, off screen, with its SQL. That is how a pane comes back in the same spot after a disconnect or a restart, whatever changed around it.
  - `Windows` in `AppState` lists the open windows and holds what they share: the closed tabs, the `Query N` numbers, and the moved tabs that their new window has not saved yet.
- **Files**: the main window saves as before, in `workspace/<connection>.json`, with the same format, so files from older versions load. An older krust should read the new ones too; that was not run. A new `layout.json` beside `connections.json` holds the panes. Window N has the same two in `windows/<N>/`. The connection's file decides which tabs exist; a tab that the layout does not know goes to the focused pane.
  - krust deletes or rewrites a file only when its tabs are safe in another one. A moved tab stays in the file of the window it left until its new window has saved it, so a crash or a failed write finds it twice and not never. A closed window's folder keeps each file whose tabs it could not show: one of a connection that `connections.json` does not list, or one that does not read.
  - A workspace file that does not read, such as one of a newer krust, moves aside to `<connection>.unreadable-<n>.json` before the first save. `main` overwrites it.
  - A window without a tab to show is not opened. So while `connections.json` does not read, only the main window opens, and no workspace or layout file changes.
- **Rules picked** (all can be changed):
  - Opening something that another window has open goes to that window and tab.
  - Closing the main window closes krust. It asks once for the pending edits of every window, and every window comes back at the next start, behind the main one. Tabs open once their connection does, in any window.
  - Closing another window closes its tabs, after the same question, and it does not come back. Reopen closed tab brings all of its tabs back in any window: a closed window counts as one of the 20 closes that krust remembers, and a disconnect keeps them. Tabs that still waited for their connection go to the main window, because nobody could see them.
  - "Back to main window" moves all tabs into the main window's focused pane and closes the window. Its splits are not kept.
  - A disconnect, a delete (also the one in the connection dialog) and a changed connection ask for the pending edits of every window. The window that asked to connect shows the SSH host key question.
  - All windows share one Redis session, which has one selected database. A switch in any window, by the picker or by `SELECT`, moves the key list and the console of all of them and closes the open keys of the old database, as one window did before. The key list and Add new key name their database, so they fail rather than act on another one.
  - A click in a pane brings the sidebar back to the connection of the tab it shows, also after the rail chose another one. A click on the rail alone never moves the panes.
  - When a connection opens, its last tab comes to the front only in the window that asked, or in one with nothing on screen. Tabs that arrive behind a dialog leave it the keyboard and the tab on screen.
  - A tab splits off only a pane with another tab. In a pane with one tab, the split items are disabled and `Ctrl \` does nothing.
- **Where the design was silent**:
  - The picture's hint "Drop on an edge to split. Drop outside the window…" is left out: "UI rules" allow no explanatory text.
  - A drop on the centre of another pane tints the whole pane with "Drop to move here". A pane's edge zone is the outer quarter. Escape ends a drag.
  - A pinned tab shows a pin where its close button was; the pin unpins it. Close all, kept from `F4b`, closes pinned tabs too, and all close items act on the tab's own pane.
  - The strip's "+" opens a query on a SQL connection and the console on Redis. S3 has none.
  - Quick open offers Split right, Split down and Move to new window.
- **Fixed on the way**:
  - After Structure was left for Data, no key reached krust until a click, also on `main`: the list that had the keyboard was gone. `TableBrowser::set_view` gives it to the rows of the view it shows, also for a jump to a column from quick open. `structure::the_keyboard_follows_the_data_and_structure_switch` fails without it.
  - Saving a connection's settings reconnected and dropped its pending edits without a word. It asks now.
  - Two connections that both had a `Query 1` drew two tabs with one element id, and the second was missing from the accessibility tree.
  - gpui-kit's own close button, drawn on Linux desktops without server-side title bars, closes the window without the question about pending edits. Read in its source and wired to the question; not run, because the test desktop draws the title bar.
- **Fixed after two reviews, 2026-12-31**. Ten problems were found by reading, and all ten were real:
  - Closing a blank Window 2 deleted its SQL when `connections.json` did not read, and a failed save during a move lost the moved SQL. Both now follow the file rule above.
  - The strip's "+" opened a query on the connection the rail had chosen, not on the one of its tab. A reconnect in one window moved the keyboard in another while the user typed. In both, the pane in use was not what `Shell` had stored.
  - After a disconnect, a dropped table or a deleted key in one window, the shortcuts of the other were dead until a click. `Shell::keep_keyboard` hands the keyboard to the tab on screen.
  - "Back to main window" took the keyboard from a dialog open there.
  - Two panes with one id in `layout.json` hung krust on connect. A layout from a file now gets new ids.
  - A Redis database switch reached only its own window.
  - Delete in the connection dialog dropped pending edits without asking for them.
  - Closing a window with more than 20 tabs lost the SQL of the oldest.
  - Found on the way: when tabs that still waited joined the main window, it showed another tab than before.
- **Tests**: 15 unit tests of the tree and 4 new ones of the files in `core`, 9 window tests in `panes.rs` and 25 in `windows.rs`. The settings test scrolls to "Show completions" now, because the new `Ctrl \` row pushed it below the fold.
- **Negative checks**: a script took 29 rules out one at a time and ran the tests that should notice. 26 were caught at once. The other three (the sidebar after a click into a pane, saving a split, saving a divider) had no test that saw them; the tests were tightened and catch them now. After the reviews the script ran the 29 again and 26 new ones, one for each rule of the fixes, and all 55 are caught. Two of the new ones were missed at first. One needed a layout saved without tabs. The other showed that GPUI tells focus changes only to the front window, so a test of the keyboard has to activate its window.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass. `KRUST_LIVE=1 cargo test -p app --test window` ran 208 tests and 207 passed, and the 249 unit tests of `core` pass. `connections_ui::verify_checks_the_certificate_and_takes_a_ca_file` fails the same way on `101f3dc` on this machine. The whole workspace suite was not run on this branch.
- **Real app** (X11, the `panes-and-windows` recipe of `verify-krust`, which adds `drag`, `close`, `restart` and `--window` to `krustctl`):
  - `docs/screens/p3c-two-panes.png`: a Postgres table and a Redis list side by side, the first tab pinned.
  - `docs/screens/p3c-drag-to-split.png` and `p3c-tab-menu.png`: the drag and the menu.
  - `docs/screens/p3c-new-window.png`: a table with a pending edit in Window 2. Applying it there wrote the row.
  - `docs/screens/p3c-close-asks.png`: closing the main window asks for the edit in Window 2.
  - `docs/screens/p3c-redis-windows.png`: the console in Window 2 after `SELECT 1`. The main window followed to DB 1, and a switch there moved the console back.
  - By hand: "+" after a click on another connection in the rail, the question of Delete in the connection dialog, and a start with a damaged `connections.json`, which changed no file. With the file repaired, both windows came back.
  - `docs/screens/p3c-after-crash.png`: Window 3 after `kill -9`, with both panes and the SQL. A query that slept while its tab was dropped outside the window ended in the new one.
- **Open**:
  - A Redis database switch closes keys that other windows show, and text typed into a value but not saved goes with them unasked, as on `main` in one window. Keys that stay open need a connection for each database.
  - A failed save shows no message, as on `main`.
  - From the code, not run: when another window takes away the tab that a dialog was opened from, the shortcuts are dead after the dialog closes, until a click.
  - Also on `main`: Close all on more than 20 tabs keeps only the last 20 for Reopen closed tab.
  - A whole pane cannot move to its own window yet, only one tab at a time. Needs design, see the open box above.
  - A tab dragged onto another krust window opens a new window; it does not join the window under the pointer.
  - No key moves the keyboard from one pane to another.
  - The main window still opens centered at 1280 by 800; the other windows open where they were.
  - Not run on Windows or macOS, nor on Wayland. There, check a drop outside the window, the window positions after a restart, and the close button.

### P4: table browser

- [x] Depends on: `P3`.
- [x] UI: "Look and type" and "Table browser and Review & apply" in the UI spec, without the editing parts, which are `P6`.
- [x] Files: `core/src/sql/browse/`, `app/src/table_browser/`. Also `SqlDriver::count` and `SqlDriver::estimate` with their `Dialect` statements, and `dev/perf-browse.ps1`.
- [x] Change: an object tree, a table tab with server-side paging, sort by column, a filter builder per column type, and quick search over text columns. Row counts use an estimate from the catalog, with an exact count on request.
- [x] Result: the user filters `type_matrix` and scrolls `big_table`.
- [x] Live: definition of done step 2 on both SQL stores. Postgres passes in window tests and in the release build. MariaDB passes in window tests; the release build repeated all of it except quick search (`P2` findings). Quick search on MariaDB ran in the release build on 2026-12-14: `user99999@` found its 1 row of `big_table` in 1,385 ms (`docs/screens/p4-mariadb-search.png`).
- [x] Perf: app memory after a scroll through 100,000 rows of `big_table` stays under 2 times idle, measured in the same run (changed 2026-12-14 from the fixed `P0` idle baseline, see "Decided"). Request time for each page stays under 150 ms on the local stores. Memory passes on `main` at `v0.1.0`: private grew 1.81 times and working set 1.51 times in each of 3 runs of `dev/perf-browse.ps1`, which now prints both and counts the runs that pass. That script reads Postgres only, so MariaDB memory is not measured. Page time passes for the reads krust shapes: key order, filters, and seek reads while scrolling, at any depth on both stores (`P4` keyset findings). Sorts on a column without an index and quick search on `big_table` take longer; that is the database's cost and accepted (MVP status, "Decided").

P4 findings, 2026-12-13 (Windows 11, Postgres 17.12 in Podman):

- Paging: `krust_core::sql::browse`. `PAGE_ROWS` is 500. `Query { filter, sort }` turns into a `Browse` per page, and `Query::page` adds the primary key, ascending, after the user's sort, so pages never overlap. `PageCache` keeps 20 pages (10,000 rows). It reads one page at a time, nearest the visible rows first, and drops the pages farthest from them. A new query clears it, and a read for an old query is dropped.
- Row count: the toolbar shows `~1,000,000 rows` from `SqlDriver::estimate`, which reads the planner's row estimate from `EXPLAIN`. It works with a filter, and it works on `type_matrix`, which was never analyzed (`reltuples` is -1). Count runs `SELECT count(*)`. Page reads correct the count: a short page makes it exact, and a full page at the estimated end raises it.
- Grid: column 0 is the row number. `NULL` is a muted mono token, and copies as empty text. Bytes show a hex preview and the size. Text shows up to 256 characters on one line, then an ellipsis. Numbers, dates, ids and uuids are mono, and numbers are right-aligned. A header click cycles ascending, descending and off. gpui-kit's own sort cycles descending first, so the grid draws its own header. `json` columns do not sort, because Postgres has no ordering for `json`. Postgres sorts `NULL` last ascending and first descending, and the grid keeps that order.
- Filters: each `ColumnKind` has its operators (`OpKind::for_kind`). "is one of" splits the value on commas. The conditions match all or any (one level, no nested groups). Chips remove one condition each. Search runs `ILIKE` over the text columns, joined with `OR`, after a 300 ms pause or at once on Enter. A server error, such as a bad number, shows in a banner, and reads stop until the query changes.
- `P6` hooks: `Grid::cell(row, data_col)` reads a loaded cell. `render_td`, `cell_label` and `cell_text` draw a cell. `Grid::columns()` and the `primary_key` field build a `RowKey`. `Grid::reload` reads again after an apply. Rows in `PageCache` are keyed by position, so pending edits must key on the primary key. The `Browser` toolbar has room for "N changes · Discard · Review & apply". `TableEvent::DoubleClickedCell` can start an edit.
- Perf, release build, median of 5 runs of `dev/perf-browse.ps1` (a run scrolls about 250 rows per step to row 100,000, which reads about 200 pages):

  | | Working set | Private |
  | --- | --- | --- |
  | Idle, before UI Automation | 44.4 MB | 28.3 MB |
  | `big_table` open | 57.5 MB | 37.2 MB |
  | After 100,000 rows | 67.6 MB (65.9–69.7) | 46.9 MB (46.5–48.7) |
  | Limit, 2 × `P0` idle | 102 MB | 52 MB |

  UI Automation turns on the accessibility tree, which adds part of the growth after idle. One run to row 300,000 ended at 71.2 MB and 50.5 MB, so memory still grows slowly past the page cache. That is not investigated. The status line's page time had a median of 11 ms per run (10–12 ms), and the worst was 30 ms.
- Page time per read, release build, median of 11 (`KRUST_LIVE=1 cargo test -p krust-core --release --test sql_conformance table_browser_reads -- --nocapture`):
  - Key order: row 0, 3.9 ms. Row 100,000, 15 ms. Row 500,000, 66 ms. Row 900,000, 107 ms. `OFFSET` walks the index, so the time grows with depth.
  - Sorted by `total`, which has no index: row 0, 137 ms. Row 100,000, 581 ms. Row 900,000, 1.13 s. The server sorts the table for each page.
  - `status = 'paid'`: row 0, 3.9 ms. Row 200,000, 161 ms.
  - Quick search for `user99999@`: 1.17 s. It scans the table with four `ILIKE`s.
  - Estimate: 1.7 ms, or 1.9 ms filtered. Exact count: 57 ms, or 88 ms filtered.
  - Keyset reads in place of `OFFSET`, and an index hint for search, are left for later.
- Gotchas:
  - `use gpui_kit::*` brings in a `test` attribute macro that hides `#[test]` ("recursion limit reached"). Unit test modules in those files import names one by one.
  - The table finds its visible rows while it paints, after the status line has rendered. In the release build the status said "Rows 0–0" until the next input. The grid now asks for another frame from `visible_rows_changed`. Window tests did not catch this, because they render frame after frame. A UI Automation run of the release build did.
  - A wide grid pushed the main area past the right edge of the window, because the tab's content sets the panel's minimum width. The tab body now sits in an absolute layer. A window test caught this: a click on Apply landed outside the window.
  - The grid renders only the columns on screen, and `cell_label` is `None` until a row's page has loaded. Tests scroll right to reach later columns and wait for labels.
  - GPUI test timers run on a fake clock. The search pause needs `cx.executor().advance_clock`.
  - Windows UI Automation sometimes finds no accessibility tree on a fresh window (2 of 8 starts in one probe). `dev/perf-browse.ps1` starts another run when that happens. Not investigated.
  - Once, during screenshots, the window shrank to its size before DPI scaling (1294 × 807) while GPUI kept the 1618 × 1009 layout, which cut off the right side. It did not happen again after a restart. Not investigated.
- Real app: the release build on a temporary `KRUST_CONFIG_DIR`, with the password written to Credential Manager by `cmdkey` (target `{id}:password.krust`). The run connected, opened `big_table`, scrolled to row 900,229, and counted 1,000,000 rows. It filtered `status is one of paid, shipped` and `total > 900` to about 49,914 rows, and sorted by `total` descending. In `type_matrix` it showed the `NULL` tokens, searched for `null` (1 row), and showed the error for `id = abc`. Screenshots: `docs/screens/p4-big-table.png`, `p4-filter-builder.png`, `p4-filtered-sorted.png`, `p4-type-matrix.png`, `p4-search.png`, `p4-error.png`.
- Not checked: macOS and Linux. Column widths last only as long as the tab. MariaDB is covered in the `P2` findings.

P4 keyset findings, 2026-12-14 (`p4-keyset` branch, Windows 11, Postgres 17.12 and MariaDB 11.8.10 in Podman):

- Seek reads: when the page cache holds a neighbor of the page it reads, `Query::page` reads from that row instead of using `OFFSET`. `PageCache::anchor` picks the last row of a full page before, or else the first row of a page after. A read backward flips every sort direction and an outer query puts the rows back in order. The `WHERE` clause has one branch per sort column (the earlier columns equal, this one past), plus a bound on the first column alone so the server can use an index on it. `NULL`s sort high on Postgres and low on MariaDB, and the seek follows each. MariaDB compares integers and decimals as `CAST(? AS DECIMAL(65, s))`, so a 64-bit id is not rounded through a double. Values are bound parameters.
- A page does not seek when it has no primary key, when a sort column is a float (its text may not round-trip), bytes, `json`, an array, a MariaDB `enum` or `set` (sorted by position, not text), or another type, or when no neighbor page is in the cache (a jump with the scroll bar). Those pages use `OFFSET`.
- Deferred join: a MariaDB `OFFSET` read past the first page selects the page's primary keys first, then joins the table on them (`JOIN (SELECT pk ... LIMIT n OFFSET m) AS page_keys USING (pk)`). Postgres keeps the plain read: with the join its sorted jump to row 900,000 got slower (754 ms to 1,274 ms).
- The live test `keyset_pages_match_offset_pages` builds a scratch table of 40 rows with `NULL`s in every sort column and ids above 2^53, and checks on both stores that every page read by seeking forward and backward matches the same page read by `OFFSET`, across 12 sorts and filters.
- Page time per read, release build, median of 11 (`table_browser_reads`). "Seek" reads from the last row of the page before; "jump" is an `OFFSET` read.

  | Read | Postgres jump | Postgres seek | MariaDB jump before | MariaDB jump | MariaDB seek |
  | --- | --- | --- | --- | --- | --- |
  | Key order, row 0 | 3.9 ms | | 2.4 ms | 2.4 ms | |
  | Key order, row 500,000 | 54 ms | 3.5 ms | 227 ms | 61 ms | 2–4.6 ms |
  | Key order, row 900,000 | 98 ms | 3.5 ms | 431 ms | 111 ms | 2–4.6 ms |
  | `total` descending, row 100,000 | 460 ms | 170 ms | 493 ms | | 394–406 ms |
  | `total` descending, row 900,000 | 890 ms | 103 ms | 1.55 s | 563 ms | 215–230 ms |
  | `status = 'paid'`, row 200,000 | 146 ms | 4.2 ms | 376 ms | 167 ms | 3.3 ms |
  | Quick search `user99999@` | 916 ms | | 1.33 s | 1.5 s | |

- Still over 150 ms: sorts on `total`, which has no index (a seek still scans the rows past the anchor and keeps the top 500), quick search, which scans the table with `ILIKE`, and on MariaDB a jump deep into a sort or filter. Each needs an index on the user's table, and krust does not create indexes.
- Real app, release build, 3 runs of `dev/perf-browse.ps1` on Postgres. The status line's page time had a median of 3 ms and a worst of 7 ms. The `p8-redis` build before this branch measured 9 ms on the same machine (11 ms in `P4`).

  | | Working set | Private |
  | --- | --- | --- |
  | Idle | 55.4 MB | 30.3 MB |
  | `big_table` open | 69.5 MB | 40.1 MB |
  | After 100,000 rows | 77.5 MB | 54.7 MB |
  | `p8-redis` build, after 100,000 rows | 76.2 MB | 54.4 MB |
  | `mvp` build, idle | 44.5 MB | 28.0 MB |
  | `mvp` build, after 100,000 rows | 74.0 MB | 55.3 MB (50.2–70.1) |
  | Limit, 2 × `P0` idle | 102 MB | 52 MB |

  Private memory after the scroll is over the limit on every build today, including `mvp`, the code that measured 46.9 MB on 2026-12-13. So no change since `P4` caused it; the same binary measures higher on the machine as it is now. It is noisy: in each set of 3 runs one run started high (idle private 45.6 MB on `mvp`, 48.3 MB on `p8-redis`) and stayed high. Measured against today's idle (28 to 30 MB), every build stays under 2 times idle. Where the memory goes on a long scroll is still not investigated.
- Window test: `big_table_scrolls` scrolls back up 1,000 rows after its jump, which reads pages backward by seeking, and checks that row n holds id n + 1 on both stores.

### P5: SQL editor

- [x] Depends on: `P3`.
- [x] UI: "SQL editor" in the UI spec.
- [x] Files: `core/src/sql/query/`, `app/src/sql_editor/`. Also `core/src/connections/{mod,session}.rs` (`Connected::open_sql_driver` and `QuerySession`), `core/tests/sql_query.rs`, `app/Cargo.toml` (`tree-sitter-sql`, `lsp-types`), `app/src/{lib,sessions,theme}.rs`, `app/src/shell/{mod,tabs}.rs`, and `app/tests/window/{main,sql_editor}.rs`.
- [x] Change: the gpui-kit `Editor` with SQL highlighting and a `CompletionProvider` for keywords, schemas, tables, and columns. Run the current statement, the selection, or the whole script. Show one result tab per statement, with affected row counts and errors at the right line. Cancel a running query. Keep a query history per connection.
- [x] Result: the user runs and cancels queries on both SQL stores.
- [x] Live: definition of done step 4.

P5 findings, 2026-12-14 (Windows 11, Postgres 17.12 and MariaDB 11.8.10 in Podman):

- Isolated sessions: each SQL editor tab opens its own `QuerySession` via `Connected::open_sql_driver`, cloning `Option<Arc<Tunnel>>` and dialing `Connected::tunnel_addr()` so SSH tunnels stay alive without a second handshake. Transactions, `SET`, temporary tables, and long queries stay isolated from the table browser and object tree. Closing a tab, disconnecting, or closing the window cancels any running query.
- Statement splitting and error lines: `core/src/sql/query/split.rs` splits scripts on top-level semicolons (handling Postgres dollar-quoting, nested block comments, `E'...'`, MariaDB `\'`, backticks, and `#` comments) and runs statements sequentially on the tab's dedicated session. Running one statement at a time keeps Postgres prepared column types on every `SELECT` in a multi-statement script and preserves prior result tabs if a later statement fails. `locate_error` maps Postgres `ServerError.position` and MariaDB `"at line N"` syntax errors onto 1-based editor lines and columns and places an editor `Diagnostic` on the failing line with a "Go to line" jump button.
- Completions: `SchemaCatalog::load` loads schemas, tables, and columns on the shared catalog driver (prioritizing `public` first, capping full `describe` calls at 200 tables) so completions stay responsive while a query executes. `SqlCompletionProvider` bridges `krust_core::sql::query::suggest` onto gpui-kit's `CompletionProvider`, showing `schema.table.column` labels with `type · nullable/not null · comment` in `detail` (popover widened to 520 px with `highlight_contains`).
- History: `QueryHistory` stores up to 200 recent runs per connection under `<config_dir>/history/<connection_id>.json` with atomic temp-file renames. Recording reloads from disk first so multiple open query tabs on one connection do not overwrite each other's history.
- Gotchas: `icons/history.svg` is not in `gpui-kit-assets` 0.13.0, so the history button uses `clock` (all 16 shell and SQL-editor icons are asserted in `theme::tests`). `gpui-base` binds `ctrl-enter`/`cmd-enter` inside `"Input"`, so `RunQuery` and `RunScript` bind in both `"SqlEditor"` and `"SqlEditor > Input"` to execute without inserting a newline. `RopeExt::offset_to_position` matches `EditorState::insert_completion`'s `position_to_offset` on multibyte UTF-8 text.
- Verification (measured): `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace --locked -j 2` pass (**211 passed, 0 failed**, including 6 live core tests in `core/tests/sql_query.rs` and 4 window tests in `app/tests/window/sql_editor.rs`). Live DoD step 4 cancel timings in the GPUI window test: Postgres `SELECT pg_sleep(30)` stopped in 113 ms (98 ms on a second run) and MariaDB `SELECT SLEEP(30)` stopped in 97 ms (99 ms on a second run), both well under the 2 s limit.
- Open items:
  - The release binary was not launched separately for `P5` screenshots; all DoD step 4 steps ran in headless GPUI window tests against the dev Postgres and MariaDB containers.
  - `SchemaCatalog` loads once when a query tab opens and does not refresh automatically after DDL until a new query tab opens.

### P6: row editing

- [x] Depends on: `P4`.
- [x] UI: "Table browser and Review & apply" and "Production connections" in the UI spec.
- [x] Files: `core/src/sql/edit/`, `app/src/table_browser/edit/`. Also `app/src/table_browser/grid.rs` and `mod.rs`, `app/src/shell/tabs.rs` (the tab gets its connection's name and Production flag), and `app/tests/row_editing.rs` with shared helpers in `app/tests/common/mod.rs`.
- [x] Change: edit cells in the grid, add rows, and mark rows for delete. Changed cells show a marker. The user reviews the generated statements, then applies or discards them. One transaction applies the whole change set. A failure rolls back and keeps the pending edits.
- [x] Unit: the change-set compiler has table tests per dialect, including `NULL` and empty-string edits. `P1`'s `changes_compile_to_one_statement_each` covers `NULL` and `''` on both dialects. `P6` adds the text `NULL` and injection strings as bound values on both dialects, plus 11 tests of the pending-edit state in `core/src/sql/edit/tests.rs`.
- [x] Live: definition of done step 3, on Postgres and on MariaDB (`P2`), in window tests and in the release build.

P6 findings, 2026-12-13 (Windows 11, Postgres 17.12 in Podman):

- State: `krust_core::sql::edit::Edits` holds the pending edits of one table tab. It keys each row on its primary key cells, never on its position, so edits follow their row through scroll, sort, filter and reload. A row whose key cell is not text (such as `NULL`) cannot be edited. A table without a primary key gets no `Edits`. The toolbar then shows "Read-only" with a lock, and a tooltip says why.
- Values: `Value::Null` and `Value::Text("")` are separate edits. An edit back to the value the row had removes the edit. Every value travels as a bound text parameter: the text `NULL` and injection strings stay text. A delete mark wins over the row's edits, and Undo on the delete brings them back.
- New rows: "Add row" puts a draft row above the data rows, with "new" in the row-number column and a green tint (the design has no draft style). Columns left alone show `DEFAULT` and stay out of the `INSERT`. A draft with no values inserts `DEFAULT VALUES`. The editor opens on the first column without a default.
- Editing: double-click, Enter or F2 opens an inline input on the cell. Enter stages, Escape cancels, and a click elsewhere stages only if the user typed. The editor's "NULL" chip sets `NULL`. A right click on a cell opens Edit cell, Set NULL (off for `NOT NULL` columns), Revert cell, Add row and Delete row or Restore row. A draft row's menu has Use default and Remove new row instead. Delete, the toolbar's trash button and the menu all toggle the mark. The menu hangs on each cell, because gpui-kit stops a cell's right click before a table-level menu sees it. A `bytea` cell's editor starts empty, because the grid holds only a preview; the new text replaces the whole value.
- Review & apply: statements run in the order the user first touched each row. The SQL preview shows the placeholders, with the bound values in a `-- values:` comment, so Copy SQL copies text to read, not a script to run. Whether the preview is open lasts until the app quits; it is not saved to disk. Only the change list scrolls, so the SQL, "Run as one transaction" and the Production tick stay in view. With the switch off, changes apply one at a time and stop at the first failure. The ones before it leave the pending list, and the error says "Applied k of n changes, then stopped." A failed transaction says "Nothing was changed: the transaction rolled back." with the server's message, code, detail and hint, and keeps every edit. Success clears the applied edits, closes the dialog and reloads the grid.
- Production: any delete adds the red "Yes, delete N rows on <connection>" box, and Apply stays off until it is ticked. The tick holds the delete count it was given, so a change to the deletes clears it.
- Live tests (`app/tests/row_editing.rs`, `KRUST_LIVE=1`, 5 tests in about 5 s): each one creates its own table `p6_<name>_<pid>_<nanos>` and drops it when it ends, so `type_matrix` and `big_table` stay as seeded. They cover `NULL` and empty text applied apart, DoD step 3 (insert, update and delete in one apply, then a read through a separate connection), a failing apply that rolls back and keeps the edits (plus the one-at-a-time mode and Undo), the Production tick, and the read-only hint.
- Real app: the release build on a temporary `KRUST_CONFIG_DIR`, with the password written to Credential Manager by `cmdkey`, against a scratch table `p6_demo`. On a plain connection it changed a status, set a note to `NULL` from the cell menu, added a row with two values and the rest `DEFAULT`, marked a row for delete, and applied the four changes in one transaction. `psql` showed all four, with the note a real `NULL`. On a connection flagged Production, Apply stayed off with a delete pending, turned on after the tick, and `psql` showed the edit and the delete. The table, the keychain entries and the config folders were removed afterward. Screenshots: `docs/screens/p6-pending-edits.png`, `p6-review-apply.png`, `p6-production-delete.png`.
- The real app found three faults the window tests missed, all fixed: the trash icon was blank (lucide `trash-2` is not in gpui-kit's bundle; `trash` is), the open SQL preview pushed the transaction switch and the Production tick below the fold, and muted and red text came out white. gpui-kit's `Label` sets its own foreground, so a color on its parent does not reach it. The table browser's labels now carry their color; other modules had the same fault, fixed in `mvp-fixes`.
- Automation: the Troupe computer-use session was not available, and the operator was using the desktop, so the run posted mouse and key messages to the krust window and captured it with `PrintWindow`, without touching the real cursor or focus. With posted input, the first edit after launch twice lost keys or left the editor open when the keys came within about half a second of the editor appearing. With waits of 1.5 s it worked, and later edits worked at once. Once a posted click on Review & apply did nothing until another click. Real mouse and keyboard input was not tried, so whether a person can hit either is not known.
- Open items:
  - Fixed in `mvp-fixes`: an `UPDATE` or `DELETE` that matches no row (the row changed its key or went away after the read) applied without a word.
  - Fixed in `mvp-fixes`: closing a tab dropped its pending edits without asking.
  - Multi-line text is edited in a single-line input. Not checked.
  - After an apply, no notice says how many rows changed.
  - Once, the first plain `cargo test` printed a rustc proc-macro panic (`RunningSameThreadGuard`) and no results. A rerun built and passed.
- Not checked: macOS and Linux. MariaDB is covered in the `P2` findings; the Production and read-only tests run on Postgres only.

### P7: dump and restore

- [ ] Depends on: `P2` and `P3`.
- [ ] UI: "Dump", "Restore", "Settings" and "Activity tray" in the UI spec.
- [ ] Files: `core/src/sql/dump/`, `app/src/dump/`.
- [ ] Change: dump and restore through the client tools. The app finds each tool on `PATH` or takes a path in settings. It warns when `pg_dump` is older than the server major version. For a tunneled connection, the tool connects to the local end of the tunnel. Progress streams to the view, and the user can cancel.
- [ ] Change: extra options. The Advanced tab takes free-text flags that are appended to the tool's argv after the app's own flags. They are split with shell-word rules and never run through a shell. Flags the app owns (host, port, user, database, password, output file, format) are rejected inline. Flags the UI already models (for example `--exclude-table-data`) are shown in the UI instead. The password reaches the tool through the environment or a temporary options file, never argv, so it stays out of the command preview and the log.
- [ ] Change: missing or old tools. The app picks the tool family from the server: `pg_dump`, `pg_restore`, and `psql` for Postgres; `mariadb-dump` and `mariadb` for MariaDB; `mysqldump` and `mysql` for MySQL. A Postgres tool must be the same major version as the server or newer. The app looks in this order: a path set in Settings → Tools, tools the app downloaded, then `PATH`. When nothing fits, the setup screen offers three ways out. (1) Download the vendor's official client tools for the needed major version into the app's data folder. There is no installer and no admin rights. The download uses HTTPS from the vendor's host and must match a SHA-256 from a manifest built into the app. (2) Choose a file. (3) Install it another way, then check again. Where the vendor ships no portable build for the platform, the screen shows the package-manager command to copy instead. Settings → Tools lists each tool with its version and where it came from, and removes downloaded ones.
- [ ] Setup: before building the manifest, confirm the vendor download URLs, archive layout, and size for each tool family on Windows, macOS, and Linux.
- [ ] Change: content per table. Each table is full (structure and data), structure only, or left out. Postgres maps these to `--exclude-table-data` and `--exclude-table`. MariaDB maps them to `--ignore-table-data` and `--ignore-table`; if the installed `mariadb-dump` lacks `--ignore-table-data`, the app runs a structure pass and a data pass into the same file.
- [ ] Change: big databases never block the app. The tool runs as a child process. The app never reads a dump file into memory: a restore streams the file into the tool's stdin in fixed-size chunks on a background task. Progress comes from bytes read against the file size, or from the archive's table of contents. Tool output goes to a log file on disk. The view keeps only the last lines and redraws at most 10 times a second, so a flood of messages cannot stall rendering. Archive restores use `--jobs`. Cancel kills the tool's process tree and deletes a partial dump file.
- [ ] Setup: this machine has no `pg_dump` or `mariadb-dump` on `PATH`. CI and the dev setup install the client tools for Postgres 17 and MariaDB 11.
- [ ] Result: the user dumps a database to a file and restores it into a new database.
- [ ] Live: definition of done step 5.
- [ ] Perf: dump and restore time for `big_table`.
- [ ] Perf: dump and restore a generated 10 GB database (`dev/seed/huge.sh`, run on demand, not in the default seed). During both runs the app keeps frame time under 16 ms at p99, answers a click in another tab within 100 ms, and keeps memory under 2 times the `P0` idle baseline. Cancel stops the tool within 2 seconds.

### P8: Redis browser

- [x] Depends on: `P3`.
- [x] UI: "Redis" and "Production connections" in the UI spec.
- [x] Files: `core/src/redis/`, `app/src/redis/`. Also `core/src/connections/session.rs` (`Session::Redis`), `core/tests/{redis_live,connections}.rs`, `app/src/{sessions,theme}.rs`, `app/src/shell/{mod,tabs}.rs`, `app/src/connections/dialog.rs` (Redis connects instead of "Coming soon"), `app/tests/window/{main,redis,connections_ui}.rs`, and `.github/workflows/ci.yml` (Redis in the live CI services).
- [x] Change: a key tree built from `SCAN MATCH` with a `:` separator, loaded page by page. A viewer and editor for string, hash, list, set, sorted set, and stream values. TTL edit. A database selector. A command console. Redis Cluster is out of scope for v1.
- [x] Result: the user finds a key by pattern and edits its value.
- [x] Live: definition of done step 6.
- [x] Perf: time to show the first 1,000 keys from a database with 1,000,000 keys. The app does not call `KEYS`.

P8 findings, 2026-12-14 (Windows 11, Redis 7.4.9 in Podman, `redis` crate 1.8.5):

- Driver: `RedisDriver` holds one `MultiplexedConnection` behind a tokio mutex, with the selected database beside it, so `SELECT` and the commands after it never interleave with another tab's. Connect times out after 10 s and each reply after 30 s. Over an SSH tunnel the client keeps the real host name (so TLS checks it) and reaches the tunnel's local port through a fixed-address DNS resolver.
- Pinned database: key tabs, the new-key dialog and deletes go through `RedisDriver::on_db(db)`, which checks the active database while it holds the connection lock. A database switch from the selector or a console `SELECT` closes the key tabs of the old database; a write that still races it fails with "active database changed to DB n (this tab is for DB m)" instead of landing in the wrong database. An earlier version checked first and wrote after, with the lock released in between.
- Key tree: `scan_page` sends `SCAN cursor MATCH pattern COUNT n` (`n` from 100 to 2,000) until it has the keys asked for, the cursor returns to 0, or 500 steps pass, and drops the duplicates `SCAN` may return. The sidebar reads 200 keys per page, with "Load more keys" at the end, and waits 300 ms after typing in the pattern box. `KeyTree` splits keys on `:` into folders with key counts.
- Values: one tab per key, titled with the key. Hashes and sets load whole (`HGETALL`, `SMEMBERS`); lists and sorted sets show their first 500 items, and streams their first 200 entries. Every type can add and remove items; hash values, list items and sorted-set scores also edit in place. Saving a string keeps its TTL. Edits apply at once. A delete asks in place, or on a Production connection opens Review & apply with the `DEL` command and a "Yes, delete key …" tick before Apply turns on.
- Console: a line splits into arguments with quotes and escapes, and replies print in `redis-cli` form with the time each command took. `SELECT` in the console moves the selector and the tree with it.
- Perf, `KRUST_LIVE=1 KRUST_PERF=1 cargo test -p krust-core --test redis_live scan_first_1000_of_1_000_000_keys -- --nocapture`, 1,000,000 keys seeded into scratch DB 15 in 2.59 s, 11 runs after a warm-up: `scan_page("*", 0, 1000)` median 7.18 ms (6.02–9.91 ms), one `SCAN` per call, and `KeyTree::build` plus flatten 2.72 ms (2.06–4.02 ms). `PING` takes 1.02 ms. `INFO commandstats` shows 12 `SCAN` calls and no `KEYS` call. The sidebar's first page is 200 keys, so it shows sooner than this.
- Real app: the release build on a temporary `KRUST_CONFIG_DIR`, with two Redis connections to scratch DB 14 (one flagged Production) and their passwords written by `cmdkey`, driven by UI Automation and posted messages. The pattern `shop:user:*` matched 2 of 11 keys. The run changed the hash field `plan` and set a 60 s TTL (Redis read 58 s back), showed a stream's entries, and ran four console commands. On the Production connection, a delete opened Review & apply, and the key was gone after the tick and Apply. DB 14, the keychain entries and the config folder were removed afterward. Screenshots: `docs/screens/p8-pattern-hash-edit.png`, `p8-stream.png`, `p8-console.png`, `p8-production-delete.png`.
- Fixed from the real-app run: the inline edit boxes for a hash value, a list item and a sorted-set score had no accessible name; they now read "Value of <field>", "Item #<n>" and "Score of <member>". The sidebar header squeezed a Production connection's name to "…" next to the tag, the database text and five buttons; Redis now leaves the database text and the "Reload keys" button to the selector row under the header, and the header gap is 4 px, so "Shop cache (pr…" shows where "…" did. A longer name still truncates in the default sidebar width.
- Gotchas: the UI Automation `SelectionItem` and `ExpandCollapse` patterns do nothing on tree rows; a posted click toggles them. A posted click must use client coordinates (`ScreenToClient`): window-rect coordinates sit 9 px off and miss a 12 px button. Once, the first `ValuePattern.SetValue` after launch stored "teamsame" for "team"; three more tries stored the right text (compare the posted-input note in `P6`).
- Verification: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2` pass (238 tests), including the live Redis suite (round trip of every type, TTL, `SCAN` without `KEYS`, console, database switch, and Redis over the SSH bastion) and 4 Redis window tests (the sidebar before connecting, DoD step 6, the Production delete tick, and the new-key dialog with a database switch that closes stale tabs).
- Open items:
  - Redis Cluster, Sentinel and TLS against a real certificate have not run. The dev Redis has no TLS.
  - Large hashes and sets load whole; `HSCAN` and `SSCAN` paging are left for later.
  - The console runs any command, including `FLUSHDB`, with no Production guard.

### P9: S3 browser

- [x] Depends on: `P3`.
- [x] UI: "S3" and "Activity tray" in the UI spec. The frames are canvas row 4 (`A+C / S3 object browser`, `S3 upload in progress`, `S3 uploads done`).
- [x] Files: `core/src/s3/`, `app/src/s3/`, `app/src/activity.rs`.
- [x] Change: list buckets, browse prefixes with paging, search by prefix, preview text and images, upload with multipart for large files, download, delete, and copy a presigned URL.
- [x] Result: the user manages objects on MinIO.
- [x] Live: definition of done step 7 (bytes compared whole, which covers the SHA-256).

#### P9 findings, 2026-12-25

- Client: `aws-sdk-s3` 1.167 without its default HTTPS client, which needs `aws-lc-rs`. `aws-smithy-http-client` with `rustls-ring` replaces it; `cargo tree` shows no `aws-lc` for Windows or macOS. Checksums are sent only where S3 requires one, because some S3-compatible stores refuse the SDK's new defaults.
- SSH tunnel: a DNS resolver sends every name to the tunnel, and only the port in the URL changes, so TLS still checks the endpoint's name. Presigned URLs are signed by a second client with the real endpoint. Tested through the bastion to `minio:9000`.
- `https://s3.amazonaws.com`, the form's example, serves only `us-east-1`. krust turns it into the region's address.
- Transfers: files over 16 MiB go up in parts of 8 MiB, 4 at a time, 3 files at once. A cancel or failure aborts the multipart upload. A download goes to a `.krust-part` file first, so a failure keeps the file that was there. A key cannot write outside the chosen folder (`../`, `C:\`, reserved Windows names).
- MinIO lists unfinished multipart uploads only when asked with the object's exact key. Without it the cleanup test passed even with the abort removed.
- gpui-kit dialogs: Enter runs the dialog's OK, which closes it, and an input's `PressEnter` event comes later. A dialog that waits for an answer or shows an error needs `.on_ok(..)` returning `false`. The older name dialog (Rename connection) still uses `PressEnter`, so an error after Enter may not show; not checked.
- Negative checks: without the abort `a_cancelled_transfer_leaves_nothing_behind` fails; with Enter on `PressEnter` `files_upload_download_and_delete` fails.
- Real app (Xvfb, Linux): folders, image and text preview, a name that is taken, and a drag and drop of 1.2 GB in 6 files including a folder. Screenshots: `docs/screens/p9-image-details.png`, `p9-upload-activity.png`, `p9-name-taken.png`.
- Built on top of the plan's list, as other S3 clients have it: drag and drop, folder upload and download, multi-select with `Ctrl` / `Shift` / `Ctrl A`, sort by size and date, New folder and New bucket, Copy S3 URI, quick open, and folder tabs that reopen.
- On the canvas, not built: Show old versions and version history, editing metadata, the "Private" line (it needs `GetObjectAcl`, which many stores and keys refuse), and Pause all.
- Deviations: database terms instead of the canvas's words ("Key", "Storage class", "Presigned URL"), per the UI rules. The details panel shows only while one object is picked. Times are UTC.
- Not built, common elsewhere: rename and move (S3 has none: a copy and a delete), server-side copy, back and forward.
- Not run: AWS, R2 or any store other than MinIO; HTTPS with a real certificate; Windows and macOS, including their file pickers and drag and drop.

### P10: packaging and release

- [ ] Depends on: every PR above. Built early, after `P3b`, at the operator's request. Of the PRs above, only `P7` is not built.
- [x] Files: `.github/workflows/release.yml`, `app/packaging/`. Also `app/Cargo.toml` (`[package.metadata.packager]`), `app/build.rs`, `app/assets/fonts/`, `app/src/{theme,lib,main}.rs`, `app/src/shell/mod.rs`, `core/src/update.rs`, `core/tests/update.rs`, `app/tests/update_check.rs`.
- [x] Change: builds for Windows (MSI), macOS (DMG), and Linux (AppImage and deb), plus an update check. Windows also gets a per-user setup.exe. Unsigned: on 2026-12-14 the operator chose not to pay for signing certificates (a Windows code-signing certificate or Azure Trusted Signing, and an Apple Developer ID). Windows SmartScreen warns on first run ("More info", then "Run anyway"), and macOS asks to allow the app in Privacy & Security.
- [ ] Live: install the Windows build on a clean machine and run the manual steps of the definition of done. Not a clean machine: the setup.exe was installed, run and uninstalled on the dev machine.
- [x] Perf: binary size, cold start, and idle memory against the `P0` baseline.

P10 findings, 2026-12-13 (Windows 11, cargo-packager 0.11.8, Postgres 17.12 in Podman):

- Packaging: cargo-packager reads `[package.metadata.packager]` in `app/Cargo.toml`, so the version, product and binary come from Cargo, and paths are relative to `app/`. `cargo packager --release --formats wix,nsis` builds the release binary, then `target/packages/krust_0.1.0_x64_en-US.msi` (14.7 MB) and `krust_0.1.0_x64-setup.exe` (10.9 MB). On first use it downloads WiX 3 and NSIS. The MSI installs per machine (`ALLUSERS=1`) with Start Menu and desktop shortcuts; its UpgradeCode comes from the identifier `io.github.tivecs.krust`, so later versions replace it. The setup.exe installs into `%LOCALAPPDATA%\krust` with no admin prompt, for work laptops without admin rights (operator's choice). Both ship `licenses/Geist-OFL.txt` and `licenses/JetBrainsMono-OFL.txt`.
- Release workflow: `.github/workflows/release.yml` builds the Windows MSI and setup.exe on `windows-latest`, the DMG on `macos-latest` (Apple Silicon only), and the deb and AppImage on `ubuntu-22.04`, the oldest runner, for older glibc. It runs on pull requests that touch packaging and keeps the installers as run artifacts. On a `v*` tag it also attaches them to a draft release; a person publishes it. On PR #5 all three jobs build: `krust_0.1.0_aarch64.dmg`, `krust_0.1.0_amd64.deb` and `krust_0.1.0_x86_64.AppImage` next to the Windows pair. The first run failed twice. The DMG stopped at "No matching IconType", because an `.icns` file has no 1024 px slot at 1x; the largest PNG is now `krust-512@2x.png`. The AppImage stopped because cargo-packager 0.11.8 downloads `AppRun` with mode 764 and the current appimagetool refuses an `AppRun` that other users cannot run; the workflow now caches `AppRun` with mode 755 first. The deb depends on `libxcb1`, `libxkbcommon0`, `libxkbcommon-x11-0` (from `ldd` on the CI build) and `libvulkan1`, which GPUI loads at run time; the Linux job prints `ldd` and the deb's control file.
- Signing: none. Windows SmartScreen warns about an unknown publisher. The macOS app gets an ad-hoc signature (`signingIdentity = "-"`), so it opens after right-click Open instead of reading as damaged. Signing needs a Windows code-signing certificate or Azure Trusted Signing, and an Apple Developer ID with notarization; cargo-packager takes both through `windows.signCommand` or `certificateThumbprint` and `macos.signingIdentity` with notarization credentials.
- Fonts: Geist 1.10.0 (Regular, Medium, SemiBold, Bold) and JetBrains Mono 2.304 (Regular, Bold), static TTFs, 1.04 MB, are built into the binary and registered at startup; the theme always uses them. Static faces, not the variable ones, because every GPUI text backend handles static faces. `app/assets/fonts/fetch.sh` downloads them and checks `SHA256SUMS`; `.gitattributes` keeps the files byte-exact. A unit test loads them into the real platform text system; the GPUI test platform's text system ignores fonts, and the headless Windows platform has no real one, so the test uses `current_platform(false)`. Without the registration the test fails with "Geist is not among [...]".
- Icon and exe: `app/packaging/icons/make-icons.ps1` draws the icon, a Geist Bold "k" in rust on a `#07080A` rounded square, into `krust.ico` (16 to 256 px) and PNGs from 32 to 1024 px. The canvas was closed, so the icon is not on the canvas yet. `app/build.rs` embeds the ICO as icon resource 1, which GPUI loads for the window and taskbar. A release build uses the Windows GUI subsystem (PE subsystem 2), so it opens no console.
- Update check: `krust_core::update::latest_release` asks `api.github.com/repos/TiveCS/krust-studio-next/releases/latest` once per start, through `ureq` 3.6 with ring (no aws-lc-rs), the system's trusted roots, a 10 s timeout, and the proxy from the environment or the Windows setting. Only `main` starts it, so tests stay offline. A newer `x.y.z` tag shows "Update available: v0.2.0" in the status bar in the accent color; a click opens the release page. Failures, 404 (no release yet) and rate limits show nothing. The live test reads ripgrep's latest release (16.0.0) through the same function. Drafts and pre-releases never count as latest.
- Real app: the setup.exe installed silently with `/S`, with no admin prompt. The installed krust, on a temporary `KRUST_CONFIG_DIR` and a password written by `cmdkey`, connected to Postgres and opened `type_matrix`: UI text in Geist, numbers and `NULL` in JetBrains Mono. Screenshot: `docs/screens/p10-installed-type-matrix.png` (compare `p3-shell.png`, in the system font). `uninstall.exe /S` removed the folder, the Start Menu entry and the uninstall key. The MSI was read through the Windows Installer API, not installed, since it needs admin rights. The test credential and the config folders were removed afterward.
- Perf (release, 11 runs of `dev/perf.ps1`, CPU about 50 % busy from other apps, as in `P0`): binary 40.3 MB (`P0`: 20.5 MB). The fonts add 1.04 MB and the update check about 0.7 MB (`ureq` with the system roots); the rest came with `P1` to `P3b` and is not broken down. Time to window median 349 ms, range 323 to 808 ms (`P0`: 758 ms). Not profiled, so the faster start is not explained and is not a claim. Idle working set median 50.4 MB, private 30.2 MB (`P0`: 51.2 MB and 26.2 MB). The build before the update check measured 46.9 MB and 29.6 MB, so the check's TLS request costs about 3.5 MB of working set.
- Disk: `target/debug/build/app` grew to 38.8 GB of old GPUI test binaries and filled drive D: mid-build. `cargo clean -p app -p krust-core` freed 53.8 GiB and kept the dependency caches. Followed up on `dev-build-size` (2026-12-14):
  - Consolidated all 6 window test files under `app/tests/window/main.rs` and set `test = false` on `[[bin]] name = "krust"`, cutting GPUI test links from 7 down to 1 (`window`).
  - Added `[profile.dev.package."*"] debug = "line-tables-only"` in `Cargo.toml`, keeping full debug info on workspace crates (`krust-core`, `app`) while trimming dependency debug info.
  - Measured on Windows 11 (clean `cargo test --workspace -j 2`: 171 passed in 12 m 47 s): `target/debug` dropped from 9.06 GB (already consolidated, before `line-tables-only`) to 5.70 GB (-37%), `target/debug/build/app` from 2.01 GB to 1.13 GB (-44%), `krust.pdb` from 616.2 MB to 310.3 MB (-50%), `window-*.pdb` from 601.1 MB to 300.2 MB (-50%, and 1 binary instead of 6), and `app-*.pdb` from 415.0 MB to 146.9 MB (-65%).
- Open items:
  - Signing on Windows and macOS.
  - A clean-machine install and the definition-of-done steps on the operator's work laptop.
  - The macOS DMG and the Linux deb and AppImage are built by CI only; none has been installed or run. The DMG is Apple Silicon only.
  - The `ring` crypto provider carries a rustls deprecation warning (no post-quantum key exchange), silenced with `#[expect(deprecated)]` in `core/src/update.rs` as in `core/src/sql/postgres/tls.rs`. Moving off it means aws-lc-rs, which needs CMake and NASM on Windows.
  - The icon belongs on the canvas for the operator's review.
  - `Version::current()` panics if the workspace version becomes a pre-release such as `0.2.0-rc.1`; a unit test fails first.
  - No setting turns the update check off; Settings (`P3c` and later) is where it belongs.

## 0.1.0 feedback

The operator ran `v0.1.0` (tagged on `main` at `e723434`, 2026-12-14) on the work laptop against the team's MariaDB and Redis. Their feedback is split into the PRs below, `F1` first. Each PR branches from `main` and targets `main`. The same rules apply as for the `P` PRs: tick the boxes you verified, add a findings block, and take screenshots under `docs/screens/<pr>-*.png`.

### Handover, 2026-12-17

For the next agent picking up this work:

- Update, 2027-01-01 (read this first): `v0.5.0` is released, and everything up to it is on `main` (PR #54). Split panes and pop-out windows (`P3c`), grid selection, paste and bulk actions (`F7`, and `F17` items 2 to 4) and the Structure tab redesign (`F14`, with `F13` items 2 and 3, the Add index chips and the Databases to show search) are built on `claude/festive-albattani-xjpnjh`, from `main` at `101f3dc`. Nothing of it is pushed: the commits are only in the session that built them, and the operator says when to push. One branch holds all three, because the last fixes cut across them; the operator decides between one PR and a split.
  - Read "P3c findings", "F7 findings, 2026-12-30", "F14 findings", "F14 review findings" and "Findings of the three features together, 2027-01-01". Each lists its choices and what stays open.
  - Evidence: `fmt` and `clippy` are clean, and `KRUST_LIVE=1 cargo test --workspace -j 2` has 864 passed and 2 failed. The two are the container failures described in the next update (`verify_checks_the_certificate_and_takes_a_ca_file`, `reads_the_latest_release_of_a_public_repo`). All 11 `verify-krust` recipes passed in the real app on X11.
  - Known risk: a draft that changes a foreign key and also the type of one of its columns can leave the table without the key, when the server refuses the new one. It happens on MariaDB, and on Postgres without "Run as one transaction". Review SQL shows the three steps.
  - Each feature had two reviews by separate agents, and the merge and the fixes after it had one each. The last round, one apply at a time in a table tab, was read by the lead agent only. All reviewers were of one model family: the second family in the operator's config was out of credits.
  - Next: `P7` (dump and restore). It waits for the operator's go. Moving a whole pane to its own window (`P3c`) needs a design.
  - To check on Windows and macOS: a tab dropped outside its window, window positions after a restart, and the clipboard in the grid. The `Ctrl+C` and S3 items of the next update are still open.
  - Waiting for the operator:
    - Whether a MariaDB draft runs as one `ALTER TABLE`. It is all or nothing and closes the cases where a changed foreign key can still be lost, but it changes Review SQL, and an error no longer names one change (`F14`).
    - Two paste rules that go beyond the approved text (`F7`): a paste on a new top row goes on in more new rows, and copied whole rows leave out a generated key.
    - Still from before: the MariaDB move warning wording, the Production typed name for a column delete, asking before "Delete table" drops a tab's pending changes, Redis `TTL` wording (`F13`), the SQL formatter (`F18` item 10) and "Undo shown" (`F16`).
- Update, 2026-12-25, evening: Tier 1 (PR #51), the `Ctrl+C` fix of `F7` with undo and redo (`F17` item 1, PR #52), and the S3 browser with the activity tray (`P9`, PR #53) are on `main`. `F3`, `F11` and the rest of `F12` are built on `claude/dreamy-darwin-8ux2k3`, with the bump to `0.5.0`. See the findings in each section.
  - Next, in the order the operator got (win for the effort): `F7` with `F17` items 2 to 4 (selection, copy, paste, bulk actions), `F14`, then `P7` and `P3c`. Each waits for the operator's go.
  - To confirm on Windows: `Ctrl+C` in the grid, and S3 file pickers and drag and drop (also right after typing, see below).
  - `verify-krust` (`.claude/skills/verify-krust/`) drives the real app on Linux by accessible names, with recipes that run as scripts (`krustctl recipe <name>`). Building it found two bugs, both fixed with a test that fails without the fix:
    - Repeated labels shared an accessibility id. With assistive technology connected a debug build panicked, and a release build left the text out. S3, Structure, Settings, the Redis console and New key had it. 19 window tests failed once accessibility was on for all of them.
    - A file dropped from another app after a key press was lost. GPUI (`gpui-pre` 0.3.16, `Window::dispatch_event`) stops hovering after a key until the mouse moves, and does not count a file drag as a move. The shell works around it (`wake_mouse_for_file_drags`). Worth reporting to GPUI.
  - The Redis command console opened without the keyboard in its field: `Shell::show_tab` took it back. Fixed; coming back to the tab gives it again too. Negative check: without the fix `the_console_takes_the_keyboard_when_it_shows` fails.
  - In a cloud container `verify_checks_the_certificate_and_takes_a_ca_file` can fail with `BadSignature` (probably another `CN=localhost` root in the system store), and `reads_the_latest_release_of_a_public_repo` fails where GitHub's API is blocked. Both failed the same way without these changes or do not touch them.
  - The canvas can be read without Troupe: `design.figcraft` is a zip with a `document.json` of absolute positions.
  - The CI failure of `hidden_databases_stay_out_of_quick_open` on Linux (also seen on `main` and PR #51) was a race in the test: quick open draws 10 rows, and with every database shown the scratch databases of parallel tests, which sort before `krust`, could fill them. The test now searches for each table. Reproduce with a database that sorts first and holds 12 tables.
- Update, 2026-12-25: Tier 1 quick wins are built and verified locally on branch `tier-1-quick-wins` (8 code commits ahead of `main`: `be1c419` through `199548c`, not pushed yet). All 471 workspace tests pass with `KRUST_LIVE=1 cargo test --workspace -j 2` (73 `app` lib, 123 `app` window, 198 `krust-core` lib, 77 `krust-core` live integration tests), plus `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`. See "Tier 1 quick wins findings, 2026-12-25" under `F19`.
  - Built on `tier-1-quick-wins`:
    - Dependabot monthly schedule and skipping Release packaging on Dependabot PRs (`be1c419`).
    - `F15`: inline editor typography, mono font, height, and padding matching cells in Data grid, Structure, and Redis (`76a9162`).
    - `F16` + `F19` + long SQL lines: window-relative Review dialog sizing, change search with original-index Undo, and read-only SQL-highlighted soft-wrapping `EditorState` in both Grid Review and Structure Review (`482bce6`).
    - `F17` items 5–9 + New table name box focus: `Ctrl/Cmd+W`, `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl/Cmd+Shift+T`, `Tab`/`Shift+Tab` cell stepping while editing, `Set NULL`, `Use default`, `Duplicate row`, `Ctrl/Cmd+S` (Review), `Ctrl/Cmd+Enter` (Apply in Review), Settings > Keyboard entries, and New table name input focus (`3531e79`).
    - `F18` items 1–9: `Ctrl/Cmd+D` (select next occurrence), `Ctrl/Cmd+Shift+L` (select all occurrences), `Ctrl/Cmd+L` (select/extend line), `Ctrl/Cmd+Shift+K` (delete line), `Alt+Up/Down` (move line), `Shift+Alt+Up/Down` (copy line), empty-selection `Ctrl/Cmd+C`/`X` (whole line), `Ctrl/Cmd+G` (Go to line bar), plus `Alt+Click` listed in Settings > Keyboard (`8052fa4`). `Ctrl+K Ctrl+D` skipped because `Ctrl+K` opens Quick Open immediately; `Shift+Alt+F` Format SQL remains open.
    - `F13` no-design items: database terms (`AUTO_INCREMENT`/`IDENTITY`, `Nullable`, `Foreign keys`, `Referenced by`, `ON DELETE`/`ON UPDATE` with `NO ACTION`/`RESTRICT`/`CASCADE`/`SET NULL`/`SET DEFAULT`, `SET NULL` disabled on `NOT NULL` columns, technical one-liners per dialect/event) and FK table list filtered by the connection's database filter (`7fdd8ea`), plus searchable `Select` swaps for SQL editor database/schema pickers, New table "in schema" picker, and Filter bar operator picker (`787ef15`).
    - Quick Open (`Ctrl+P`) searching column names across visible schemas via lazy bulk `catalog_tables`, keeping empty-query results clean, ranking tables/actions ahead of columns within each match tier, and jumping to/selecting the picked column (`199548c`).
  - Still open after Tier 1:
    - Designed and approved, not built: `F17` items 1–4 (undo/redo, multi-row/cell selection, bulk actions), `F7` (grid copy/paste & Windows `Ctrl+C`), `F11` (foreign key peek and picker), `F14` (Structure tab redesign, taking in `F13`'s Add foreign key card, Type/Default free-text pickers, Add index chips, and Databases to show search), `F12` (filter bar option `A`), `F3` (value editor).
    - Waiting for operator go / decisions: pushing `tier-1-quick-wins` & opening PR, "Undo shown" in Review search (`F16`), Redis `TTL` wording (`F13`), SQL formatter (`F18` item 10), `F11` click-on-`FK` behavior, three Structure tab decisions, and go for `P9` (S3), `P7` (dump and restore), and `P3c` (splits and pop-out windows).
- Update, 2026-12-22: the operator approved the designs for `F14` (Structure tab, with `F13`'s pickers), `F11` (foreign key peek and picker), the rest of `F12` (filter bar, option `A`) and `F17` (grid selection, undo and redo). Their canvas rows are listed in each section. None is built, and building them waits for the operator's go. Pictures of every approved screen that is not built are in `docs/design/` (see its `README.md`), for agents that cannot open the canvas.
  - The operator builds from a remote session, not on the laptop, which is short on disk space.
  - Build order proposed to the operator, ranked by win for the effort (estimates, not measured). It replaces the older "build `F7` first" order below. The operator has not said go yet:
    1. `F16` and `F19`: Review dialog size and SQL highlighting.
    2. `F15`: inline editor text size.
    3. `F18`, items 1 and 2: `Ctrl D` and select all occurrences. The other shortcuts come later.
    4. `F13`, items without design: database terms, and the foreign key table list following the database filter.
    5. `F17`, item 1: undo and redo of pending edits. It does not depend on multi-row selection.
    6. `F7` with `F17`, items 2 and 4: grid selection, copy and paste, with the Windows `Ctrl+C` fix.
    7. `F17`, item 3: actions on all selected rows. After 6.
    8. `F11`: foreign key peek and picker.
    9. `F14`: Structure tab redesign.
    10. `F12`: filter bar, option `A`.
    11. `F3`: value editor. After 6.
  - Open question for the operator: whether 1 to 4 ship as one PR with a commit each, so CI runs once. Otherwise one PR per change, as usual.
  - Also still open: where the Review dialog's search goes (`F16`), and the three Structure tab decisions listed below.
- State on 2026-12-17, evening (the bullets after it are older and kept for history):
  - Released: `v0.4.0` is published on GitHub (tagged at `5d7404b` by the Release workflow's manual run with a `tag` input, PR #46; tag pushes from cloud sessions get 403, so use that run). `main` is at `a4c310c`.
  - After `v0.4.0` on `main`: PR #47 moves the workflows to the Node.js 24 actions (`checkout@v7`, `upload-artifact@v7`, `download-artifact@v8`) and adds `.github/dependabot.yml`. Open follow-up: Dependabot runs weekly and its PRs run the full CI and packaging; change it to monthly and skip packaging on Dependabot PRs, to save the operator's CI minutes.
  - Rules: the "UI rules" in `AGENTS.md` (database terms stay technical, searchable dropdowns past 5 options, no inline picker lists, editors keep the cell's font, dialogs size from the window, SQL is always highlighted, beat the apps users know, new layouts wait for the operator's design on the Troupe canvas). `GEMINI.md` imports `AGENTS.md` for Gemini CLI, and `CLAUDE.md` does for Claude Code.
  - `0.4.0` feedback, collected 2026-12-17, nothing built yet (see "0.4.0 feedback"):
    - `F13` database terms and searchable pickers in the Structure tab. Ready without design: the term changes, the foreign key table list following the database filter, and the swaps of plain menus for the existing searchable `Select`.
    - `F14` Structure tab redesign, designed (2026-12-22): add and change a foreign key from the column's row; takes in `F13`'s Add foreign key card and the Type / Default dropdowns.
    - `F15` inline editors draw smaller text than the cell (`.xsmall()`); ready.
    - `F16` Review dialogs too small and without search; size ready, search placement to confirm.
    - `F17` grid basics: undo / redo, multi-row selection and bulk actions, copy many, shortcuts; designed (2026-12-22).
    - `F18` SQL editor shortcuts (`Ctrl D` and nine more); ready.
    - `F19` SQL highlighting in Review; ready.
  - Designed and approved, not built: `F7` (grid select, copy, paste; canvas row "Grid: select, copy, paste", y=15600) and `F3` (value editor; row "Value editor: long text and JSON", y=14300). Build `F7` first: `F3` touches the same grid double-click and cell menu.
  - Waiting for the operator:
    - whether a click on a grid `FK` tag opens the referenced table (`F11`);
    - three Structure tab decisions (see "P11b findings"): the MariaDB move warning wording, the Production typed name for a column delete, and asking before a tree rename or delete drops a tab's drafts;
    - a go for `P9` (S3), `P7` (dump and restore, which needs research on downloading client tools) and `P3c` (splits and pop-out windows).
  - Small, ready: the New table name box focus, full long SQL lines in the Review SQL preview (with `F19`), Ctrl P searching column names, a "Copy as" menu after `F7`.
  - Talk to the operator in feature names ("table structure editing", "value editor", "grid copy and paste"), not bare codes like `P11`.
  - Ask before anything public: tags, releases, publishing.
  - Dev setup: Docker Hub may answer 429 for the bastion's `alpine:3.22`. A stand-in built from the local `postgres:17` image with the same `sshd_config`, tagged `localhost/krust-dev-bastion` and started with `docker compose … up -d --no-build`, runs the SSH tests. In a cloud container dockerd can die between turns; restart it and `docker start` the `krust-dev-*` containers before live tests.
  - Dev setup on Windows: start Podman with `podman machine start` before `podman compose -f dev/compose.yaml up -d --wait`.
  - The design canvas only has Inter, so text set to JetBrains Mono or Geist draws in Inter there. The app bundles both fonts in `app/assets/fonts`.

- `main` (at `9bea693`) has all `v0.2.0` work (`F1` PR #16, `F4d` PR #19, `F1b` PR #20, `F4a` PR #21, `0.2.0` release bump PR #22, `F5` PR #23, `F4c` PR #24), the `0.2.0` feedback plan (PR #25), plus `F5b` (PR #26), `F6` (PR #27), and `F8` (PR #28). Branch each new PR from `main` and open it against `main`, one PR per section below. Follow `AGENTS.md` for checks, live tests, and screenshots.
- `v0.2.0` shipped (`F4a`, `F4d`, `F1b`, `F5`, `F4c`, tagged `v0.2.0` and published as Latest on GitHub). `F5b`, `F6`, `F8`, `F9` and `F10` are on `main` post-`v0.2.0`.
- `0.3.0`: PR #32 (`F4b`) also bumps `app` and `krust-core` to `0.3.0`, so `v0.3.0` covers `F5b`, `F6`, `F8`, `F9`, `F10` and `F4b`. After it merges, the operator tags `v0.3.0` on `main` and the Release workflow builds a draft. `F7`, `F3`, `P12` and `P11` go to the next round.
- Remaining `0.2.0` feedback items (tracked under `## 0.2.0 feedback`):
  - `F9` (SQL editor autocomplete) merged in PR #30 and `F10` (auto-reconnect) in PR #31; `main` is at `efcaabe`.
  - `F7` (grid copy, multi-cell selection, and paste: fix Windows single-cell `Ctrl+C`, row copy, context menu copy/paste, rectangular block selection, paste with auto-created draft rows).
  - `P12` (workspace persistence across disconnect/reconnect and app restarts).
- Remaining `0.1.0` round items: `F4b` (right-click menus for tabs, connections, tree items) is built on `claude/laughing-newton-mg8kfl` from `main`, waiting for review (see "F4b findings"). Then `F3` (value editor dialog with JSON formatting), then `P11` (table management DDL — needs the operator's UI decision before any code).
- `F5b` A/B check: `F5b` (PR #26) colored PK/FK cell values while keeping the `F5` header tint. Once the operator tests it, if the header tint distracts, a small follow-up PR removes it and keeps only the value colors.
- Screenshots note: `F5b`, `F6`, and `F8` were verified on a headless Linux VM (Postgres 17.12, MariaDB 11.8.10, Redis 7.4.9 in Docker), so real-app Windows screenshots were not captured for them yet.
- Decided by the operator: no paid code-signing certificates; slow reads on unindexed sorts and searches are the database's cost, not krust's; Redis "connect anyway" when the server has no password is not wanted (`F2`); edit-mode cell right-click menu keeps `Cut/Copy/Paste/Select All` plus cell actions (`F6`); multi-row paste past table end auto-creates draft rows (`F7`); Postgres query editor uses Database + Schema dropdowns (`F8`).
- Closed with the operator, 2026-12-16: the clipped left edge in one 0.1.0 screenshot ("Expiry" and "Field" in the Redis key view) was only the screenshot's crop, not a bug.
- Releases: `v0.3.0` is published as Latest; `v0.2.0` is published; `v0.1.0` is published on GitHub (not Latest). Never push tags or publish without the operator's go.

### F1: 0.1.0 bug fixes

- [x] Depends on: nothing. Land this first.
- [x] Bug, data safety: Redis values that are not valid UTF-8 are corrupted on save. `core/src/redis/driver.rs` turns every value into text with `lossy_utf8` (and `String::from_utf8_lossy`), which replaces invalid bytes. The value view shows the garbled text, and "Save value" writes it back, so the original bytes are lost even when the user changed nothing. Seen on a 3,072-byte binary String written by a .NET app. The same path covers hash fields and values, list items, set and sorted set members, stream fields, and key names.
  - Change: keep raw bytes from the driver up to the view (`Vec<u8>`, or an enum `Text(String) | Bytes(Vec<u8>)`). Show a value that is not UTF-8 as "Binary · N bytes" with a hex preview, and offer no text edit for it. A key name that is not UTF-8 must still open, rename and delete by its raw bytes.
  - Live: a test writes a binary String, a binary hash field and a binary list item to the dev Redis (scratch keys, deleted afterward), opens each, checks that the view says binary and offers no Save, and checks with `GET`/`HGET`/`LINDEX` that the bytes are unchanged.
- [x] Bug: the SQL editor renders white in the dark app. Cause: `app/src/krust-theme.json` has no `highlight` section, so gpui-component 0.13 `Theme::apply_config` (`theme/schema.rs`) keeps `HighlightTheme::default_light()`, which sets the editor's background and syntax colors. It has been white since `P5`; no screenshot of the editor was ever taken. Change: add a dark `highlight` section in Krust colors (editor background `#07080A`, the UI spec's text colors, and readable keyword, string, number and comment colors). Result: a screenshot of the SQL editor with a query, `docs/screens/f1-sql-editor.png`.
- [x] Bug: with tabs from two connections open (for example a MariaDB table and a Redis key), switching to the other connection's tab leaves the breadcrumb, sidebar and title on the old connection. They must follow the active tab's connection (UI spec, "Shell"). A window test switches between a MariaDB tab and a Redis tab and checks the breadcrumb each time.
- [x] Moved in from `F2` and `F4` (small UX gaps, same PR): a field's error sits under the field, a failed save scrolls to it and focuses it, and long footer errors wrap; picking a table or key whose tab is out of view scrolls the tab strip to it.
- [ ] To confirm with the operator: one screenshot showed the left edge of the main area cut off ("Expiry" and "Field" clipped). It may only be a crop.

F1 findings, 2026-12-14 (`f1-bug-fixes` branch, Windows 11, Postgres 17.12, MariaDB 11.8.10 and Redis 7.4.9 in Podman):

- Binary values: `krust_core::redis::RedisBytes` holds a value's exact bytes. `as_text()` is `Some` for UTF-8; `display()` gives the text, or "Binary · N bytes · " and a hex preview of the first 64 bytes. `RedisValue` holds `RedisBytes` for strings, hash fields and values, list items, set and sorted set members, and stream fields. The writes that name an existing item (`hash_set` and `hash_del` fields, `set_remove`, `zset_add` and `zset_remove` members) take `impl AsRef<[u8]>`, so text and bytes both work. In the key view a binary String shows read-only, with its size and hex and no "Save value"; a binary hash value or list item keeps Edit off; binary fields and members still remove, and a sorted set score still changes, by their exact bytes. Stream entry ids stay text.
- Tests: `binary_values_come_back_byte_for_byte` (core, live) writes a 10-byte gzip-like value through a raw connection as a String, a hash field name, a hash value, a list item, a set member and a sorted set member, and checks that each reads back byte for byte and that removes and score changes hit the exact member. `binary_values_show_read_only_and_keep_their_bytes` (window, live) seeds binary values through Lua, opens them, checks the hex label and that there is no Save, clicks Edit on the binary hash value (nothing opens), and checks the stored bytes are unchanged.
- Still open: key names that are not UTF-8 are listed lossily. Opening one finds no key ("This key no longer exists"), so nothing is written, but such a key cannot be viewed yet. Fixed in `F1b`.
- SQL editor: `theme::install` sets `highlight_theme` from gpui-kit's dark highlight theme with the editor surfaces on Krust tokens (`#07080A` background and gutter, `#EDEEF0` text, `#0F1013` active line, `#5C6069` and `#8A8E97` line numbers). `main_window_paints_the_core_version_in_the_dark_theme` checks the editor background and text.
- Breadcrumb: `Shell::focus_tab` makes the tab's connection active, from a tab click, from opening a tab, and when closing a tab hands focus to the next one. The sidebar, rail, breadcrumb and status bar follow. `Shell::breadcrumb` returns the path, because the test platform does not paint the title bar. `switching_to_another_connections_tab_moves_the_breadcrumb` (window, live) switches between a Redis Console tab and a Postgres table tab; with the fix removed it fails at "after the Redis tab".
- Checks: `cargo fmt --all --check`, clippy with `-D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2`: 252 passed, 0 failed.
- Real app, release build on a temporary `KRUST_CONFIG_DIR`, passwords written by `cmdkey`, two scratch keys seeded through Lua and deleted afterward: the SQL editor draws dark with colored SQL (`docs/screens/f1-sql-editor.png`); a 16-byte binary String shows "Binary · 16 bytes · 1f 8b 08 00 ff fe 80 c3 28 00 01 02 03 fa fb fc" with no Save (`f1-redis-binary.png`); clicking the Query tab from that Redis key tab moves the breadcrumb, rail, sidebar and status bar to Dev Postgres (`f1-breadcrumb.png`).
- The clipped left edge in the operator's screenshot did not show up here; still to confirm with the operator.

F1 UX findings, 2026-12-14 (the small `F2` and `F4` items, added to the same PR):

- Field errors: `form::Draft::config`, `form::name` and `SshDraft::tunnel` return `form::Invalid { slot, message }`, where `Slot` is `Name`, `Field(Field)` or `Ssh(SshField)`. The dialog shows the message under that input (`field-error`, role Alert), focuses the input, and scrolls the form to the child that holds it with `ScrollHandle::scroll_to_item`; `ConnectionDialog::form_child` maps a slot to that child and must follow the order of `render_form`. Typing in any field clears it; switching the store type clears it. The empty name reads "Connection name is required". Problems that are not about one field (keychain, driver and save errors) stay in the footer.
- Footer: the status wraps instead of being cut off, and scrolls past about four lines (`max_h` 96 px). A refused connection ("error connecting to server: No connection could be made because the target machine actively refused it. (os error 10061)") shows on two lines (`docs/screens/f1-footer-error.png`).
- Tab strip: `Shell::focus_tab` calls `scroll_to_item` on the strip's `ScrollHandle`, so every path that focuses a tab (sidebar, tab click, open, close) brings it into view. `dod_step_6_pattern_search_all_types_ttl_console_and_delete` relied on the strip never scrolling; it now scrolls the strip back before clicking the first tab.
- Tests: `a_field_problem_shows_under_the_field_and_moves_the_focus_there` (window) scrolls the form down, saves with an empty name, and checks the error is under Name, Name is back in view and takes typed text, and the next save moves to "SSH host is required" further down; with the scroll removed it fails. `picking_an_open_table_scrolls_its_tab_into_view` (window, live) opens 15 query tabs after a table and clicks the table in the sidebar; with `scroll_to_item` removed it fails. The SSH footer check in `stores_krust_cannot_open_yet_and_ssh_say_so_in_the_dialog_footer` now reads the field error.
- Checks: fmt, clippy with `-D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2`: 256 passed, 0 failed.
- Real app, release build on a temporary `KRUST_CONFIG_DIR`: Save with an empty name shows "Connection name is required" under Name, with the focus in it (`docs/screens/f1-field-error.png`).

### F2: connection dialog and Redis auth

Status: done. The field errors and footer wrap landed in `F1`; the Redis "connect anyway" item was declined by the operator on 2026-12-14 and is not to be built.

- [x] Depends on: nothing.
- [x] Files: `app/src/connections/dialog.rs`, `app/src/connections/form.rs`.
- [x] Change (done in `F1`): field errors sit directly under their field. Today `form.rs` (`required(text, "Name")`) returns "Name is required" and the dialog shows it in the footer next to the buttons, so the operator read it as the Redis Username field. The Name field is the first field, above Color, and is often scrolled out of view. A failed save scrolls to the first field with an error and focuses it. The message says "Connection name is required". Optional: when Name is empty, suggest one from the host and database.
- Declined, do not build: Redis with a password typed but none set on the server. The server answers `AUTH` with "AUTH <password> called without any password configured for the default user". The usual .NET client (StackExchange.Redis) ignores that error, so the team believed the server had a password. The idea was that krust connects anyway and warns. Today krust shows the server's error, which is correct: the operator clears the password field.
- [x] Change (done in `F1`): long errors in the dialog footer show in full (wrap, or expand on click) instead of being cut off.
- [x] Live: a window test saves with an empty Name and checks that the error sits under Name and Name has focus (done in `F1`).

### F3: value editor dialog with JSON

- [x] Depends on: `F1` (raw bytes).
- [x] Files: a new `app/src/value_editor/`, used from `app/src/redis/key_view.rs` and `app/src/table_browser/`.
- [x] Change: every text value can open in a wide dialog (about 80% of the window) with a multi-line editor: Redis strings, hash values, list items, set and sorted set members, stream fields, and text and `json` cells in the table browser. Open it with an "Open editor" button or a double-click; it also opens read-only just to read a large value. Reuse the `P5` editor (`EditorState`, with the `F1` dark highlight theme) and highlight JSON.
- [x] Change: JSON. When the value parses as JSON, offer Format (2-space indent) and Minify. Invalid JSON shows the parse error with its line. Save writes the value in its original compact form unless the user chooses "Save formatted". Values like the .NET app's `{"$id":"1","$values":[...]}` must round-trip byte for byte when only formatted for reading.
- [x] Change: this replaces the single-line inline input for long or multi-line text, which closes the `P6` open item "Multi-line text is edited in a single-line input".
- [x] Live: a window test opens a hash field holding minified JSON, formats it, saves without "Save formatted", and checks with `HGET` that the stored bytes are unchanged. Another edits a value and checks the new bytes.
- [x] Design approved by the operator, 2026-12-16 (canvas row "Value editor: long text and JSON", frames `Value editor / 1 JSON formatted for reading`, `2 Edited, JSON broken`, `3 Long text, read only`).
  - Dialog about 80% of the window: header with the value's name (cell column and row id, or Redis item / field) and its table or key, store type and connection; Esc closes. Toolbar: JSON status ("Valid JSON" green, or the parse error in red with line and column, e.g. "Line 11, column 46: a comma is missing before "Price""), Format, Minify, Wrap lines, and "Ln, Col · lines · bytes" on the right. Editor: line numbers, JetBrains Mono 13/20, JSON colors (keys info blue, strings green, numbers and booleans amber); the error line gets a red tint and a red mark in the gutter.
  - A JSON value opens already formatted, while the stored value stays compact. Formatting for reading is not a change: the footer says "No changes", Save is disabled, and "Save formatted" is the only way to store the formatted text. After a real edit the footer shows "N lines changed" with Discard and Save (Ctrl S).
  - Saving a value that was valid JSON and no longer parses asks once: "This is no longer valid JSON. Save anyway?" A value that never was JSON saves without that question. Format and Minify are disabled while the JSON is broken.
  - Read only (connection set to read only, a table without a primary key, a query result, or a binary value): a "Read only" badge, the reason in the footer in plain words, Copy and Close; long text wraps and line numbers count real lines.
  - Opening: in the data grid a double-click keeps editing short single-line values in the cell and opens the dialog for long, multi-line or JSON values. The cell menu gets "Open in editor", and Shift+Enter opens it from the selected cell. In the Redis key view the existing expand button in the value inspector opens it.

#### F3 findings, 2026-12-25

- `core/src/json.rs` checks, formats and minifies JSON by moving only the whitespace between tokens. Numbers (`1.10`, `1e400`), escapes, key order and duplicate keys stay byte for byte. Nesting depth does not use the stack.
- `app/src/value_editor/` knows nothing of tables or Redis: it gets the stored text and `Access`, and emits `Save(text)`. A one-line JSON object or array opens formatted and an edit is saved in the style it was stored in: compact, or spaced as Python and MariaDB write it. A value stored on several lines is shown and saved as it is. Uneven one-line spacing becomes even after an edit.
- Grid: `Grid::editor_for` is the one place that decides which editor a cell opens (`EditorKind`). JSON, multi-line text and text over `LONG_TEXT_CHARS` (120) open the dialog. `Shift+Enter` and "Open in editor" open it for other cells. Tab only selects such a cell. A save is a pending edit.
- Redis: strings, hash values and list items can be edited. Set and sorted set members, stream fields and values that are not UTF-8 are read only. A failed save keeps the dialog open with the text and the error. Query results open read only.
- Line ends: text that uses `\r\n` throughout keeps it. Mixed line ends are labelled and stay where they are.
- Negative checks: without the stored style, the CRLF restore, the kept text after a failed save, the question on close, the "no longer valid JSON" question, the read-only checks or the choice of the dialog, a named test fails for each.
- A 1 MB one-line JSON value opened from a grid cell held the UI thread for 76 to 93 ms (5 runs, release build, longest gap of a 1 ms timer; 155,441 lines once formatted). A key took 29 to 47 ms. Minify took 0.77 s (one run). A Redis key with a 1 MB value stalled for 0.7 s because rows drew all of the text; they now draw one cut line, not timed again.
- Deviations: Format puts every item on its own line, where the picture keeps small objects on one. The Redis view had no expand button, so each value got one. Clicking the JSON error moves the cursor there.
- Open: multi-line text pasted into the inline input still loses its line breaks. The dialog cannot turn `NULL` into empty text; the inline editor can. Not checked on Windows or macOS.
- Screenshots: `docs/screens/value-editor-*.png`. Recipe: `krustctl recipe value-editor`.

### F4: navigation

`F4` is split into four PRs, built in the order `F4a`, `F4b`, `F4c`, `F4d` (with `F5` between `F4a` and `F4b`). The tab strip scroll is done in `F1`:

- [x] Change (done in `F1`): opening a table or key from the sidebar, or switching to its tab, scrolls the tab strip so that tab is fully visible (`app/src/shell/mod.rs`).

### F4a: database filter

The operator's MariaDB has dozens of databases, and the tree shows all of them. Build this first.

- [x] Depends on: nothing.
- [x] Files: `core/src/model/` (the connection), `core/src/connections/` (load and save), `app/src/connections/dialog.rs`, `app/src/shell/tree.rs`.
- [x] Change: "Databases to show" per connection: "All" (the default) or a chosen list. It sits in the connection dialog for Postgres and MariaDB, as a list of the server's databases with checkboxes, loaded on demand with Test connection's settings. It is saved in `connections.json` as an optional field; a file without it loads as "All" (test with a 0.1.0 file). The tree shows only the chosen databases, with a quiet "Show all N databases" row at the end that shows the rest until the connection closes.
- [x] Change: a filter box at the top of the sidebar tree ("Filter databases and tables"). Typing narrows the tree to databases and tables whose name contains the text, case-insensitive, and expands the matches. Escape or the clear button empties it. It works without any setup and on top of "Databases to show". For Redis it filters the loaded key list the same way, without a new SCAN. Built with two deviations, see the findings: matches are not expanded, and Redis keeps its existing Pattern field.
- [x] Change: when the connection's Database field names a database, the tree opens with that database expanded. Already true since `P3`; now covered by a test.
- [x] Live: a window test sets "Databases to show" to one scratch database and checks the others are hidden and come back with "Show all"; a window test types in the filter box and checks the tree narrows; a test loads a `connections.json` from 0.1.0 unchanged. Screenshots: `docs/screens/f4a-*.png`.

F4a findings, 2026-12-14 (`f4a-db-filter` branch, Windows 11, Postgres 17.12, MariaDB 11.8.10 and Redis 7.4.9 in Podman):

- Data: `SqlConfig.shown_schemas: Option<BTreeSet<String>>`, where `None` lists every schema. It sits on `SqlConfig`, not `Connection`, so Redis and S3 connections cannot carry it. `#[serde(default, skip_serializing_if = "Option::is_none")]` means a 0.1.0 file loads as All and a connection without a filter saves byte for byte as before. The dialog never saves an empty set. A hand-edited `[]` lists only the "Show all" row.
- Dialog: a "Databases to show" card ("Schemas to show" on Postgres) follows the TLS card, with All and Only these. The first time Only these is chosen, the dialog reads `schemas()` through `checked_config` and `connect`, as Test connection does. The card shows "Loading databases…" and a "Load list" or "Reload list" button. A failed load goes to the footer, and an unknown SSH host key gets the usual trust prompt. The list offers the saved picks plus every name the server listed. A saved pick therefore shows ticked before the load, and an unticked pick stays in the list. `form::shown_schemas` refuses Only these with nothing ticked as `Slot::ShownSchemas`, "Pick at least one database, or choose All" ("schema" on Postgres). The message shows under the list, and the form scrolls to the card. `Draft::config` leaves the field `None`, because it is not needed to connect; `save` adds it. Switching the store type resets the choice.
- Tree: `ObjectTree::new` takes the filter, and the tree keeps a session-only `show_all`. One function, `object_filter`, decides each schema from the filter, `show_all` and the filter text, and `rows()` uses it for the schema rows and for the "Show all" row. A schema shows when the connection shows it. With filter text it also needs a name match, which then lists all its objects, or it must be open with a loaded object that matches. A chosen name the server no longer has is skipped. The quiet last row reads "Show all N databases" ("schemas" on Postgres), where N counts every schema on the server. The filter box reads "Filter databases and tables" ("Filter schemas and tables"), and its clear button and Escape empty it. When nothing matches, the tree says "No matches". The loading and empty notes use the same word.
- Deviations from the plan text: name matches are not expanded, because opening every matching database would start one table load each and dozens at once on the operator's server. Opening one by hand shows all its tables, because its name matched. Redis is covered by the existing "Pattern (e.g. user:*)" field in `app/src/redis/tree.rs`, which runs `SCAN MATCH` on the server; there is no second Redis filter box.
- Already there: `app/src/shell/mod.rs` has opened the MariaDB connection's Database (Postgres `public`) since `P3`. This PR only passes the filter in the same call.
- Tests: `a_0_1_0_file_lists_every_schema_and_saves_back_byte_for_byte` and `a_database_filter_survives_a_reload` (core, `connections::store`); `only_these_with_nothing_ticked_is_refused_under_the_card` (app, `connections::form`). `only_the_chosen_databases_show_until_show_all_and_the_filter_narrows_them` (window, live) creates three scratch databases as root and a table `ledger` in the first, picks it through the dialog, and checks: the tree lists it alone, expanded; the filter box keeps the other two hidden even when their names match; "Show all N databases" brings them back; `<TAG>_BETA` narrows to one closed database; `LEDGER` shows the open database by its table; clearing restores the list. It drops the databases afterward. `saved_picks_show_ticked_and_an_empty_pick_is_refused_under_the_card` (window, no server) opens a saved filtered connection, sees both picks ticked, fails a load on port 1 into the footer, unticks both, and checks Save is refused under the list and nothing changed; then All saves `None`.
- Negative checks, each a sed on the fix, rerun, and restore: dropping `skip_serializing_if` failed the 0.1.0 test (`"shown_schemas": null` added). Ignoring the connection's filter in `object_filter`, passing `None` from the shell, dropping the "Show all" row, ignoring name matches in the filter, and not opening the Database each failed the live window test. Saving an empty pick failed the form unit test and the second window test. Not listing saved picks before the load failed the second window test.
- Gotchas: `ssh_tunnels::an_ssh_connection_saves_its_tunnel_and_keeps_the_ssh_secret_out_of_the_file` scrolled the form down 600 px and then clicked the SSH switch. The new card makes the form taller, so the switch was out of view; the test now scrolls back up first. Adding the field also needed `shown_schemas: None` in the `SqlConfig` literals of the tests, including the test module of `core/src/sql/postgres/tls.rs`.
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2` passed: 273 passed, 0 failed (36 `app` unit, 55 `window`, 137 `krust-core` unit, 4 `connections`, 5 `redis_live`, 26 `sql_conformance`, 6 `sql_query`, 2 `ssh_tunnel`, 2 `update`).
- Real app: `cargo build -p app --release`, then `target/release/krust.exe` with `KRUST_CONFIG_DIR` set to a new temp folder, a MariaDB connection as root on the dev server, the password through `cmdkey`, and twelve demo databases next to `krust` (13 in all). Edit connection, Only these: the list loaded, and billing, payments and shop were ticked (`docs/screens/f4a-picker.png`). After Save, `connections.json` held `"shown_schemas": ["billing", "payments", "shop"]` and no password, and the tree listed the three with shop open and "Show all 13 databases" last (`docs/screens/f4a-tree-filtered.png`). Show all, then "ing" in the filter box: billing, marketing and reporting (`docs/screens/f4a-filter-box.png`). Afterward the demo databases were dropped, the keychain entry deleted, the app stopped and the temp folder deleted.
- Still open: "Databases to show…" in the connection's right-click menu (`F4b`), and keeping hidden databases out of the palette (`F4c`). "Show all" lasts until the connection closes and cannot be undone sooner, as planned.

### F4b: right-click menus

- [x] Depends on: nothing. The tab menu was planned for `P3c`; build its close items here, and leave the split and window items to `P3c`.
- [x] Change: right-click menus.
  - Tab: Close, Close others, Close tabs to the right, Close all.
  - Connection in the rail and the sidebar header: Connect or Disconnect, Edit, Rename, Duplicate, Delete, and "Databases to show…" (from `F4a`). Today the operator has to select a connection and then press the edit button.
  - Table in the tree: Open, Open in SQL editor, Copy name.
  - Redis key in the tree: Open, Copy key, Delete (through the existing Production guard).
  - Every destructive item asks first, as today. Pending edits in a closed tab ask first, as the close button does.
- [x] Live: window tests for the tab menu's close items and the connection menu's Edit, Rename and Delete.

#### F4b findings, 2026-12-15

Built on `claude/laughing-newton-mg8kfl` from `main` at `efcaabe`, on a headless Linux VM with Postgres 17.12, MariaDB 11.8.10 and Redis 7.4.12 in Docker.

- **Menus** use gpui-kit's `ContextMenuExt::context_menu`. Each item calls the same `Shell` method as the matching button, so a menu item never skips a check the button makes.
  - **Tab** (`app/src/shell/menus.rs`): Close, Close others, Close tabs to the right, then Close all. An item whose list is empty is disabled; for example, "Close tabs to the right" is disabled on the last tab. `Closing::Tab` became `Closing::Tabs(Vec<TabTarget>)`, so the close button and every menu item go through `Shell::close`. Closing tabs with pending edits asks first. One tab keeps the old text ("Discard 1 change to big_table?"). For several tabs the dialog reads "Discard N changes?", and its detail names the tabs.
  - **Connection**, on its rail button and on the sidebar header (`sidebar-header`):
    - "Disconnect" while the session is open or connecting, otherwise "Connect". Disconnect goes through the existing `Closing::Connection`, so pending edits ask first.
    - Edit opens the connection dialog.
    - Rename opens a small dialog (`app/src/shell/rename.rs`). It starts with the current name selected; Enter saves, and an empty name shows "Enter a name".
    - Duplicate saves "<name> copy" with a new id, and copies the password and SSH secret in the keychain. It selects the copy but does not connect it.
    - SQL connections only: "Schemas to show…" (Postgres) or "Databases to show…" (MariaDB) opens the dialog scrolled to that card (`ConnectionDialog::reveal_shown_schemas`).
    - Delete asks first: "Delete <name>?". The detail says that the settings and keychain secrets go, that this cannot be undone, and how many tabs close and how many pending changes are dropped. Confirming deletes the connection, its secrets, its session, its tree and its tabs.
  - **Table in the tree** (`app/src/shell/tree.rs`): Open, Open in SQL editor, then Copy name.
  - **Redis key in the tree** (`app/src/redis/tree.rs`): Open, Copy key, then Delete. Delete opens the key view's own review dialog (`ProdDeleteDialog`, now `pub(crate)`) with `DEL <key>`. A Production connection still needs the "I understand" tick before Apply. On another connection the dialog shows no tick box and Apply is enabled. Once the key is deleted, its row and its tab go away.
- **Deviations**:
  - "Open in SQL editor" opens a new query tab with `SELECT * FROM "public"."type_matrix" LIMIT 100;`. The name is quoted by the dialect, and the query is not run; the user runs it.
  - Copy name copies the bare table name (`type_matrix`), not `schema.table`. It is the name a user types in a query once the schema is focused (`F8`).
  - The Postgres label is "Schemas to show…", matching the dialog card's own label.
  - The connection Delete confirm reuses the discard dialog (`discard::confirm`), so its ids are `discard-dialog`, `discard-cancel` and `discard-confirm`.
- **Gotchas**:
  - Under the test feature, `.test_support()` wraps an element in `Observed<…>`. `tree_row` therefore returns `impl IntoElement + InteractiveElement + ParentElement + Styled`, not `Stateful<Div>`. It takes `Palette` by value, because in edition 2024 a returned `impl` captures every reference argument's lifetime.
  - The connection dialog's root has no `test_support`. Tests look for its `test` button instead.
  - A scratch table first named `f4b_tabs_…` fuzzy-matched `quick_open`'s `bt` query when both suites ran in one binary, and broke that test. The prefix is now `f4_menu`.
  - Clearing an input in a window test needs `ctrl-a` and then `backspace` in one step. Backspace alone deletes one character.
- **Tests** (`app/tests/window/context_menus.rs`):
  - `connection_menu_renames_duplicates_edits_and_deletes` (no database needed) covers:
    - Rename from the rail menu with Enter, and the empty-name error.
    - Duplicate: the config and the password are copied, and the copy is selected and not connected.
    - The sidebar-header menu's Connect and Edit items.
    - "Schemas to show…" scrolls the dialog to the card.
    - Delete: Cancel keeps the connection. Confirm removes it and its password, and leaves the copy.
  - `tab_table_and_connection_menus_on_postgres` (live) covers:
    - The table menu's Open, "Open in SQL editor" (the text is checked and the query run, giving 3 rows), and Copy name (clipboard).
    - Close tabs to the right, which is then disabled.
    - Close others with a pending edit asks first; Cancel keeps the edit.
    - Close, and Close all with confirm. The scratch rows are unchanged.
    - The connection menu's Disconnect.
  - `redis_key_menu_copies_and_deletes_a_key` (live) covers Copy key, Open, and Delete with no tick on a non-Production connection. The key, its row and its tab are gone afterwards.
- **Negative checks**, each restored afterwards:
  1. Tab menu items calling `close_now` instead of `close`: the Postgres test failed at the expected discard dialog.
  2. Duplicate not copying the password: the connection test failed (the password was `None`).
  3. A non-Production key delete still needing the tick: the Redis test failed (Apply disabled).
  4. The "to the right" list always empty: the Postgres test failed (`Query 1` still open).
  5. `reveal_shown_schemas` not scrolling: the connection test failed (the card was not visible).
  6. A deleted key's tab not removed: the Redis test failed.
- **Real app** (Xvfb, `KRUST_CONFIG_DIR` in a temp folder, scratch Redis keys `f4b:demo:*` removed afterwards):
  - `docs/screens/f4b-connection-menu.png`: the rail menu.
  - `docs/screens/f4b-tab-menu.png`: the tab menu.
  - `docs/screens/f4b-table-menu.png`: the table menu.
  - `docs/screens/f4b-open-in-sql-editor.png`: the query that "Open in SQL editor" inserts.
  - `docs/screens/f4b-rename-dialog.png`: the Rename dialog.
  - `docs/screens/f4b-delete-connection.png`: the Delete confirm, with "Its 3 open tabs close".
  - `docs/screens/f4b-redis-key-menu.png`: the Redis key menu.
  - `docs/screens/f4b-redis-key-delete.png`: the review dialog on a non-Production connection. Apply then removed `f4b:demo:greeting`, and the tree showed 2 keys.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed, and so did `cargo test -p app --lib` (49). `KRUST_LIVE=1 cargo test -p app --test window context_menus:: quick_open::` passed 6 of 6, twice. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 338 tests and 331 passed: `49` app lib, `73/76` app window, `156` core lib, `4` connections, `4/5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `0/2` ssh_tunnel and `1/2` update. All 7 failures are environmental and the same as on `F9` and `F10`: the 5 SSH tests have no bastion (Docker Hub 429), `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store. All 3 `context_menus::` tests passed.
- **Open**:
  - The tab menu's split and window items wait for `P3c`.
  - Menus for schemas, views, Redis folders and S3 objects were not in scope.
  - Windows was not run here.

### F4c: quick open

- [x] Depends on: nothing; uses the `F4a` filter if it has landed.
- [x] Change: `Ctrl P` and `Ctrl K` open the palette from the UI spec ("Shell"). Typing filters tables (all open connections, fuzzy) and Redis keys already loaded in the tree; Enter opens the tab. Databases hidden by "Databases to show" stay out. Actions (new query, new connection, settings) can come later.
- [x] Live: a window test opens the palette, types part of a table name, presses Enter, and checks the tab opens.

F4c findings, 2026-12-15 (`f4c-quick-open` branch, Windows 11, Postgres 17.12, MariaDB 11.8.10 and Redis 7.4.9 in Podman):

- Data and reuse: `app/src/palette/matcher.rs` defines one entry type, `PaletteEntry` (`kind`, `name`, `database`, `connection_name`, `connection_color`, `production`, `target: TabTarget`). `ObjectTree::loaded_tables` in `app/src/shell/tree.rs` reuses `object_filter` with an empty needle, so databases hidden by `shown_schemas` stay out unless "Show all" was clicked, and collapsed visible schemas keep their loaded tables searchable. `ObjectTree::load_visible_schemas` loads unloaded shown schemas in the background when Quick Open opens without changing `schema.open`, caches results in `schema.objects` (one `driver.tables` call per schema, reused by later opens and sidebar expands), skips hidden and already-loaded or failed schemas, and guards `reload` auto-open with `object_filter` so hidden databases are never loaded. `RedisKeyTree::loaded_keys` in `app/src/redis/tree.rs` returns the already-scanned keys in the active database without triggering a new `SCAN`. `Shell::palette_snapshot` collects entries and `LoadingProgress` across every open connection in rail order and sorts each Redis connection's keys by display name.
- Matching and ranking: `match_name` and `filter_entries` match case-insensitively on `entry.name` using a typed `MatchRank` enum whose derived order guarantees `Prefix < Substring < Fuzzy`. Ties break alphabetically by name, then by connection order, so two `users` tables keep their order and stay distinct via connection dot, connection name, optional Production tag, and schema or `DB n` label.
- View, live updates, and gpui-kit check: `gpui_kit::component::command::Command` was inspected before writing UI and not used. Its `Cancel` handler clears a non-empty query on the first Escape instead of closing the palette, its single-line `Input` consumes `Up` and `Down` before the parent `"Command"` context sees them, and custom row children disable layout caching and lack explicit test IDs. `QuickOpen` in `app/src/palette/mod.rs` sits inside `window.open_dialog` with `uniform_list` (28 px full-width rows, 13 px text, Krust tokens), captures `MoveUp`, `MoveDown`, `Enter`, and `Escape` ahead of `Input`, and emits `QuickOpenEvent::Open(TabTarget)` directly into `Shell::open_tab`. While open, `Shell` observes each open SQL tree and pushes refreshed entries into `QuickOpen::set_entries`, keeping the typed query intact, preserving the selected row by `TabTarget` identity via `select_after_refresh`, and showing a muted footer status (`"Loading tables from N databases…"`) until loads finish. Failed schema loads stay out quietly and keep showing their error in the sidebar tree when expanded.
- Bindings and shortcuts: `Shell` binds `ctrl-p` and `ctrl-k` (`cmd-p` and `cmd-k` on macOS) to `OpenQuickOpen` and adds an `open-quick-open` search button in the left rail above Settings. `app/src/settings/shortcuts.rs` adds one `"Quick open"` entry (`shortcut-quick-open`) with both `Ctrl P` and `Ctrl K` chords (`Cmd P / Cmd K` on macOS), matching how `Edit cell` lists `Enter / F2`.
- Tests: 7 unit tests in `app/src/palette/` (ranking tiers, case-insensitivity, non-matches, empty query and disambiguation, selection preservation by identity on refresh, loading footer labels, bundled icons), 3 unit tests in `app/src/shell/tree.rs` (`shown_schemas` exclusion, `show_all`, collapsed visible schema, unloaded and loading visible schema filtering), updated `settings::shortcuts` unit test and `app/tests/window/settings.rs` (`Quick open`, `Ctrl P`, `Ctrl K`), and 3 live window tests in `app/tests/window/quick_open.rs` (`ctrl_p_and_ctrl_k_filter_open_tabs_across_connections_and_escape_closes` across Postgres and Redis DB 10, `hidden_databases_stay_out_of_quick_open` on MariaDB, and `closed_shown_database_loads_on_open_without_expanding_tree` verifying closed shown databases load on open, Enter opens the tab, the sidebar stays collapsed and reuses the cache, and hidden databases are never loaded).
- Negative checks: skipping `ranked.sort()` failed `prefix_beats_substring_beats_fuzzy`; dropping `.to_lowercase()` failed `matching_is_case_insensitive`; dropping `object_filter` in `loaded_tables_from` failed `loaded_tables_excludes_databases_hidden_by_shown_schemas` and `hidden_databases_stay_out_of_quick_open`; dropping the `ctrl-k` binding timed out `ctrl_p_and_ctrl_k_filter_open_tabs_across_connections_and_escape_closes`; dropping the `K` chord failed `primary_modifier_formats_for_each_platform` and `settings_shows_general_keyboard_and_about_only`; removing `load_visible_schemas` in `Shell::open_quick_open` timed out `closed_shown_database_loads_on_open_without_expanding_tree`; removing identity lookup in `select_after_refresh` failed `select_after_refresh_preserves_selected_entry_by_identity`.
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2` passed: 286 passed, 0 failed (46 `app` unit, 58 `window`, 137 `krust-core` unit, 4 `connections`, 5 `redis_live`, 26 `sql_conformance`, 6 `sql_query`, 2 `ssh_tunnel`, 2 `update`).
- Real app: debug build `target/debug/krust.exe` launched with a temp `KRUST_CONFIG_DIR` and Dev Postgres (127.0.0.1:15432) plus Dev MariaDB (127.0.0.1:13306) passwords stored via `cmdkey`, driven by `ui.ps1`. The first screenshot caught rows collapsing to intrinsic width inside `uniform_list`; adding `.w_full()` stretched the selection highlight and right-aligned connection and schema metadata across the 560 px palette (`docs/screens/f4c-quick-open.png`, query `t`, 6 ranked matches with `type_matrix` ahead of `big_table`). Down + Enter opened the tab and closed the palette; Escape closed a reopened palette. Process, keychain entries, and temp folder were deleted afterward.
- Still open: S3 object entries (wait for `P9`), and macOS `Cmd P` / `Cmd K` live run (covered by shortcut unit tests on Windows). Palette actions (new query, new connection, settings) are done; see "F4c palette actions" below.

### F4c palette actions

- [x] Depends on: `F4c`.
- [x] Change: the palette (`Ctrl P` / `Ctrl K`) also runs app commands: New query, New table, Add new key, Open command console, Refresh, Run query, Run script, Close tab, Connect, Disconnect, New connection and Open settings. One table of commands feeds both the palette and Settings > Keyboard. A command that does not apply now is not listed.
- [x] Live: window tests type "new query", "settings" and "new connection", press Enter, and check that a query tab, the Settings dialog and the connection dialog open. A command that does not apply (Run query without a query tab, Connect while connected) is not offered.

Palette actions findings, 2026-12-16 (`palette-actions` branch from `main` at `50dc104`, Linux container, Postgres 17.12, MariaDB and Redis in Docker):

- Data shape: `app/src/commands.rs` (moved from `app/src/settings/shortcuts.rs`) holds one static `COMMANDS` table. Each `Command` has an id, a Keyboard group, a plain-word label, its chords, and `run: Option<Run>`. Settings > Keyboard lists the commands that have chords, so its rows are unchanged. The palette lists the commands that have a `Run`. `Run` is an enum of the 12 palette commands. `Run::applies(&Situation)` decides whether one is offered, from a plain snapshot that `Shell::situation` builds: whether a connection can be added, the shown connection's state (`Closed`, `Connecting`, `Sql { has_schema }`, `Redis`, `Failed`) and the shown tab (`Table`, `NewTable`, `Query { can_run }`, `RedisKey`, `RedisConsole`). A command that does not apply is left out rather than shown and failing. `Shell::run` calls the same method as the button or shortcut for each command, so the palette adds no second way to do anything.
- Rows: `PaletteEntry` carries a `Pick` (`Open(EntryKind, TabTarget)` or `Run(Run)`) and an optional connection. Commands that act on the shown connection show its dot and name, and a command's shortcut shows in a key chip on the right. The prompt reads "Open a table or key, or run an action", and the footer reads "Enter to choose".
- Ranking: commands and tables go through the same matcher (prefix, then substring, then fuzzy, then name). With an empty query the commands that apply come first, in table order (create, tab, connection, app), then the tables and keys as before. With nothing typed, the user has not said what they want, and the few commands that apply now are more use than the first ten of possibly hundreds of tables in tree order. Listing them first also shows that the palette runs commands. Run query is not first, so Enter on an empty palette opens a new query and never runs one.
- Decisions: Connect and Disconnect match the connection menu. There is no "Reconnect", because that would be new behaviour. New table uses the shown tab's schema, or else the opened (or first shown) schema in the tree (`ObjectTree::default_schema`). Commands without a shortcut (New connection, Close tab, and others) stay off Keyboard.
- Focus bug, also on `main`: closing the tab that has the keyboard left nothing focused, so `Ctrl P` and `Ctrl N` did nothing until a click. The tab's close button already did this on `main`, and the palette's Close tab and Disconnect hit it every time. The first fix, a focus-lost listener, passed the window tests but failed in the app. There, the closing palette was the last element with focus, so GPUI's restore target was outside the shell. `Shell::close_now` now gives the keyboard to the shell before it removes the tab on screen, if the shell had it. The window tests do not reproduce the app's frame order (the test with dialog motion on passed with the listener as well), so the app was checked by hand.
- Tests: unit tests in `app/src/commands.rs` (unique ids and groups, one row per `Run`, what is offered with no connection, an open SQL connection, Redis and a closed connection, and per tab), `app/src/palette/matcher.rs` (commands and tables rank by the same matcher, command rows name their connection and keys, a selected command stays selected on refresh), and `app/src/shell/tree.rs` (`default_schema`). Window tests in `app/tests/window/palette_actions.rs`: `the_palette_opens_settings_and_a_new_connection` (no connection: exactly New connection and Open settings are offered, and "new query" finds nothing), `palette_commands_follow_the_connection_and_the_active_tab` (live: the first rows, new query, run query, close tab, disconnect, connect, new table) and `ctrl_p_works_after_the_tab_with_the_keyboard_closes` (live, close button). `settings.rs` checks that commands without a shortcut stay off Keyboard.
- Negative checks (each restored and compared with `cmp`):
  - Making `Pick::Run` do nothing failed both palette window tests.
  - Dropping the commands from the snapshot (`.take(0)`) failed both palette window tests.
  - `applies` returning true for everything but Connect failed 4 unit tests in `commands` and both palette window tests.
  - Keyboard listing commands without chords failed `settings_shows_general_keyboard_and_about_only`.
  - Listing commands after the tables failed `palette_commands_follow_the_connection_and_the_active_tab` on its first rows.
  - Removing the shell's focus move in `close_now` failed `ctrl_p_works_after_the_tab_with_the_keyboard_closes` and `palette_commands_follow_the_connection_and_the_active_tab`.
  - Ranking commands ahead of tables while typing failed `actions_and_tables_rank_by_the_same_matcher`.
  - Keeping only a selected table across a refresh failed `select_after_refresh_keeps_a_selected_action`.
- Real app: a debug build on Xvfb, with a temp `KRUST_CONFIG_DIR` and the password in a private keyring, was driven through its own window only. From the palette, Connect, New query, Run query, Open settings, Disconnect and New connection worked. After Close tab or Disconnect from the palette, and after the tab's close button, `Ctrl P` opened the palette again. Screenshot: `docs/screens/palette-actions.png`, a query tab with its result and the palette with nothing typed: 8 commands, then `big_table` and `type_matrix`.
- Checks: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -j 2 -- -D warnings` passed. The touched window tests (`palette_actions::`, `quick_open::`, `settings::`, `context_menus::`, `workspace::`, `main_window::`) passed 18 of 18 with `KRUST_LIVE=1`. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 433 tests and 431 passed: `63` app lib, `104/105` app window, `192` core lib, `4` connections, `15` ddl_conformance, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. Both failures are environmental and known: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store.
- Open:
  - S3 entries wait for `P9`.
  - macOS `Cmd P` was not run.
  - Searching column names (`P11`) is a separate PR.
  - Not checked: closing a tab with pending edits through the discard dialog, which closes with a delayed focus restore.

### F4d: settings dialog

- [x] Depends on: nothing.
- [x] Change: a Settings dialog shell per the UI spec ("Settings"), with General and About, and Keyboard listing the shortcuts. Tools waits for `P7`.
- [x] Live: a window test opens Settings and checks Keyboard lists today's shortcuts (`Ctrl P` lands later in `F4c`, see findings).

F4d findings, 2026-12-14 (`f4d-settings` branch, Windows 11, Postgres 17.12, MariaDB 11.8.10 and Redis 7.4.9 in Podman):

- Dialog and entry points: `app/src/settings/mod.rs` opens a 680 px modal Settings dialog with a left menu holding General, Keyboard and About only (Appearance, Connections, Tools and Activity stay out until their features land). `app/src/shell/mod.rs` adds the gear button ("Settings") at the bottom of the left rail and binds `OpenSettings` to `ctrl-,` on Windows and Linux and `cmd-,` on macOS. `Shell` now tracks and takes initial focus so `ctrl-,` works right after window open and after closing a dialog, and `open_settings` returns early if a dialog is already active. Escape and the header Close button close the dialog, while `on_ok` returns `false` so pressing Enter inside Settings does not dismiss it.
- General: `settings::config_folder` resolves the folder where `connections.json` lives from the active store path (or `StoreError::Load`/`Save` parent) and falls back to `krust_core::connections::config_dir`, honoring `KRUST_CONFIG_DIR`. It renders inside a read-only selectable `Input` in JetBrains Mono.
- Keyboard: `app/src/settings/shortcuts.rs` keeps all 12 current shortcuts from `shell`, `sql_editor`, `table_browser`, `table_browser::edit` and `Dialog` in one static `SHORTCUTS` table grouped under General, SQL editor and Table browser, so `F4c` adds `Ctrl P` with one entry. Typed `Key` and `Platform` values format `Primary` as `Ctrl` on Windows and Linux and `Cmd` on macOS, while `Ctrl Space` stays `Ctrl Space` on all platforms. The initial 440 px body height clipped the last three Table browser rows in the first release screenshot; raising the body to 520 px with 28 px rows fits all three groups cleanly while keeping `overflow_y_scroll`.
- About: shows `krust`, `krust_core::VERSION` (the same constant the status bar paints), a clickable `https://github.com/TiveCS/krust-studio-next` link, and the workspace license from `Cargo.toml` (`MIT` via `option_env!("CARGO_PKG_LICENSE")`).
- Tests: 7 unit tests in `app/src/settings/` (platform formatting for `MacOs` and `Other`, unique ids and group coverage, bundled icons, section list, config folder resolution, workspace license) and 2 window tests in `app/tests/window/settings.rs` (`gear_button_and_shortcut_open_settings_and_escape_or_close_closes_it` and `settings_shows_general_keyboard_and_about_only`). Because `F4c` has not landed yet, the Keyboard window test checks today's shortcuts (`New query` with `Ctrl N`, `Run query` with `Ctrl Enter`, `Run script` with `Ctrl Shift Enter`, `Open settings` with `Ctrl ,`, `Show completions` with `Ctrl Space`) rather than `Ctrl P`. Negative check: removing the `ctrl-,` binding caused the shortcut test to time out waiting for `settings-dialog`, and setting `readonly(false)` caused the General test to fail when typed text mutated the path.
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2`: 263 passed, 0 failed.
- Real app: release build `target/release/krust.exe` launched against a temporary `KRUST_CONFIG_DIR` and driven via `ui.ps1`. Clicking the rail gear button opened General showing the temp folder path; typing into the Config folder field left the path unchanged; Keyboard listed all 12 shortcuts across the three groups (`docs/screens/f4d-settings-keyboard.png`); About showed `krust v0.1.0`, the repository link and `MIT` (`docs/screens/f4d-settings-about.png`); Escape closed the dialog. The process was stopped and the temp folder deleted afterward.
- Still open: `Ctrl P` and `Ctrl K` will be added to `SHORTCUTS` when `F4c` lands; macOS `Cmd` key rendering and `cmd-,` dispatch are verified by unit tests on Windows and have not run on macOS.

### F1b: Redis key names that are not UTF-8

- [x] Depends on: `F1` (`RedisBytes`).
- [x] Files: `core/src/redis/{mod,driver,tree}.rs`, `app/src/redis/{tree,key_view,new_key}.rs`, `app/src/shell/tabs.rs`, `core/tests/redis_live.rs`, and `app/tests/window/redis.rs`.
- [x] Change: carry Redis key names as raw bytes (`krust_core::redis::RedisKey(RedisBytes)`) from `SCAN` through `KeyTree` (`b':'` splitting), `KeyDetails`, every key command (`TYPE`, `TTL`, reads, writes, `EXPIRE`, `PERSIST`, `RENAME`, `DEL`), `app/src/redis/`, and `TabTarget::RedisKey`, deleting `lossy_utf8`. Format keys as UTF-8 text when printable and free of `\`, otherwise escape `\` as `\\` and control or non-UTF-8 bytes as `\xNN`, keeping every byte string distinct.
- [x] Unit: escape tests cover UTF-8, `\xff`, `\\`, control bytes, and injectivity across all 256 byte values plus `KeyTree` splitting of non-UTF-8 and literal backslash keys.
- [x] Live: core live test seeds non-UTF-8 String and Hash keys plus a literal backslash sibling and verifies `SCAN`, `KeyTree`, `TYPE`, `TTL`, read, write, `EXPIRE`, `PERSIST`, `RENAME`, and `DEL`; window live tests open, view, and delete non-UTF-8 keys in place and through the Production guard and confirm removal with `EXISTS`.
- [x] Real app: release build lists, opens, and deletes a seeded non-UTF-8 key (`docs/screens/f1b-redis-binary-key.png`).

F1b findings, 2026-12-14 (`f1b-redis-binary-keys` branch, Windows 11, Postgres 17.12, MariaDB 11.8.10 and Redis 7.4.9 in Podman):

- Key representation: `krust_core::redis::RedisKey` wraps `RedisBytes` and carries raw bytes end to end across `ScanPage`, `KeyDetails`, `KeyTree`, `RedisDriver`, `RedisDb`, `RedisKeyTree`, `RedisKeyView`, `ProdDeleteDialog`, `NewKeyDialog`, and `TabTarget::RedisKey`. `app/src/shell/mod.rs` required no edits, and `app/src/redis/console.rs` stayed text-only. `lossy_utf8` in `core/src/redis/driver.rs` was deleted.
- Display escaping: `RedisKey::display` (and `fmt::Display`) uses `utf8_chunks()` to keep valid printable UTF-8 as is (`Cow::Borrowed` when free of `\` and control characters), escape `\` as `\\`, and escape control and invalid UTF-8 bytes as `\xNN`. Because `b':'` is ASCII, escaping composes across `KeyTree`'s `b':'` segments, so folder prefixes, tree labels, element ids, and tab ids are unique per raw byte sequence.
- Driver commands: every `RedisDriver` and `RedisDb` key command sends `key.as_bytes()` to Redis, including new `rename_key(&RedisKey, &RedisKey)` (`RENAME`). No rename UI exists in krust yet, so rename is covered in `core` and `core/tests/redis_live.rs` without widening `app/src/shell/mod.rs` or `app/src/redis/tree.rs`.
- Tests: 2 unit tests (`key_escape_preserves_utf8_escapes_bytes_and_backslashes_and_is_injective` in `core/src/redis/mod.rs` and `splits_non_utf8_keys_on_colon_byte_and_keeps_backslash_keys_distinct` in `core/src/redis/tree.rs`), 1 core live test (`non_utf8_key_names_round_trip_through_scan_read_rename_and_delete` in `core/tests/redis_live.rs`), and 2 window live tests (`non_utf8_key_names_open_and_delete_by_raw_bytes` and `non_utf8_key_deletes_through_production_guard` in `app/tests/window/redis.rs`). Negative checks: restoring lossy UTF-8 conversion in `scan_page_in` failed the core live test and both window live tests; dropping backslash escaping in `escape_key_bytes` failed both unit tests.
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2` passed (**268 passed, 0 failed**: 35 `app` unit, 53 `window`, 135 `krust-core` unit, 4 `connections`, 5 `redis_live`, 26 `sql_conformance`, 6 `sql_query`, 2 `ssh_tunnel`, 2 `update`).
- Real app: release build `target/release/krust.exe` launched with a temporary `KRUST_CONFIG_DIR` and keychain entry for DB 13 against a seeded `\xff\xfe:blob` String key. Driven via `ui.ps1`, the tree listed folder `\xff\xfe` and leaf `blob`, opening it showed `\xff\xfe:blob`, `String`, `32 bytes`, `3567 s`, and `"Hello from a non-UTF-8 Redis key"` (`docs/screens/f1b-redis-binary-key.png`), and in-place delete removed it (`EXISTS` returned `0`). The key, keychain entry, process, and temp folder were removed afterward.
- Still open: UI for renaming Redis keys does not exist yet and is outside `F1b`; when added later, it can call `RedisDb::rename_key` with `RedisKey::from(new_text)`.

### F5: key column colors and foreign keys

- [x] Depends on: nothing.
- [x] Files: `core/src/sql/postgres/mod.rs` and `core/src/sql/mariadb/mod.rs` (`describe`), `core/src/model/` (kept `ForeignKey` next to `TableDetails` and `TableRef` in `core/src/sql/mod.rs`), `app/src/table_browser/grid.rs`.
- [x] Change: `describe` also reads foreign keys (column, referenced table and column). Postgres reads `pg_constraint`; MariaDB reads `information_schema.KEY_COLUMN_USAGE`.
- [x] Change: the grid header colors primary key columns in one color (with the existing `PK` tag) and foreign key columns in another (with an `FK` tag whose hover hint names the referenced table and column). Both stay readable on the dark theme and are not the Production red.
- [x] Live: the conformance suite checks the foreign keys of a scratch pair of tables on both stores; a window test checks the PK and FK tags.

F5 findings, 2026-12-15 (`f5-key-columns` branch, Windows 11, Postgres 17.12 and MariaDB 11.8.10 in Podman):

- Foreign key metadata: `krust_core::sql::ForeignKey` holds `column: String`, `referenced_table: TableRef`, and `referenced_column: String`, stored as `TableDetails.foreign_keys: Vec<ForeignKey>`. It sits in `core/src/sql/mod.rs` beside `TableDetails`, `TableRef`, `ColumnInfo`, and `IndexInfo` so `core/src/model/` stays independent of SQL catalog types. A composite foreign key produces one `ForeignKey` entry per local column in constraint key order.
- Catalog queries: `PgDriver::describe` reads `pg_constraint` (`contype = 'f'` and `conparentid = 0`) and zips `conkey` and `confkey` with `unnest(c.conkey, c.confkey) WITH ORDINALITY`, joined to `pg_attribute`, `pg_class`, and `pg_namespace` by bound OID `$1` and ordered by `conname, ord`. `MariaDbDriver::describe` reads `information_schema.key_column_usage` filtered by bound `(table_schema, table_name)` with non-null referenced schema, table, and column, ordered by `constraint_name, ordinal_position`.
- Grid header styling: `ColumnKey` in `app/src/table_browser/grid.rs` classifies each column as `Plain`, `Primary`, `Foreign`, or `PrimaryAndForeign`. Primary key columns use Krust warning amber (`#E5B54B`, `palette.warning`) and foreign key columns use Krust info blue (`#6C9EF8`, `cx.theme().info`), coloring both the header cell background via `TableDelegate::th_bg` (at 10% opacity) and the column name label. Neither color uses Production danger red (`#F2555A`). A column that is both PK and FK keeps the PK header color and displays both the amber `PK` tag and the blue `FK` tag. Each tag carries `.id(...)` (`("pk-tag", col)` and `("fk-tag", col)`) and `.test_support()`. Hovering an `FK` tag opens a tooltip reading `References <schema>.<table>(<column>)` (joined and deduplicated if a column participates in multiple FKs), overriding the outer column header tooltip because GPUI picks the deepest hovered tooltip request first. `default_width` reserves extra width per key tag so tags do not crowd narrow columns.
- Tests: 2 unit tests in `app/src/table_browser/grid.rs` (`pk_and_fk_use_distinct_non_danger_colors` and `fk_hint_formats_single_composite_and_deduplicated_targets`), 2 live conformance tests in `core/tests/sql_conformance.rs` (`postgres::describe_reads_single_and_composite_foreign_keys` and `mariadb::describe_reads_single_and_composite_foreign_keys`, covering a PK+FK single-column FK and a reverse-ordered composite FK), and 2 live window tests in `app/tests/window/key_columns.rs` (`key_columns_show_pk_and_fk_tags_colors_and_hover_hints` and `mariadb_key_columns_show_pk_and_fk_tags_colors_and_hover_hints`, checking PK+FK, PK-only, FK-only, plain headers, painted header tints, and hovering each `FK` tag to verify its distinct tooltip text).
- Negative checks: returning an empty `foreign_keys` vector in both SQL drivers failed both conformance tests; removing `.tooltip(...)` on `key_tag` failed both window tests on the hover hint assertion; mapping `ColumnKey::Foreign` to `palette.warning` failed both the color unit test and both window tests (`FK header tint was not painted`).
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2` passed (**279 passed, 0 failed**: 38 `app` unit, 57 `window`, 137 `krust-core` unit, 4 `connections`, 5 `redis_live`, 28 `sql_conformance`, 6 `sql_query`, 2 `ssh_tunnel`, 2 `update`).
- Real app: release build `target/release/krust.exe` launched with a temporary `KRUST_CONFIG_DIR` and a temporary Windows Credential Manager entry for dev Postgres (`127.0.0.1:15432`). Against scratch tables `f5_customers`, `f5_orders`, and `f5_order_items`, `order_id` showed amber header styling with both `PK` and `FK` tags, `line_no` showed amber with `PK`, `customer_id` showed blue with `FK`, and hovering `customer_id`'s `FK` tag painted `References public.f5_customers(id)` (`docs/screens/f5-key-columns.png`). Scratch tables, keychain entry, process, and temp folder were removed afterward, and `dev/check.sh` passed all 14 checks.
- Still open: `ForeignKey` omits constraint names and `ON UPDATE`/`ON DELETE` actions, which `P11` can add when DDL management is built (`P11a` reads both). Clicking an `FK` tag does not yet jump to the referenced table.

### F5b: key column colors on cell values

- [x] Depends on: `F5` (`ColumnKey`).
- [x] Files: `app/src/table_browser/grid.rs`, `app/tests/window/key_columns.rs`.
- [x] Change: color cell values in primary key (and PK+FK) columns amber (`palette.warning`) and foreign key columns blue (`cx.theme().info`) on displayed text and binary hex previews, while keeping `NULL`, `DEFAULT`, loading ellipses, and byte-size suffixes muted, and keeping the `F5` header tint for the operator's A/B check.
- [x] Unit and live: unit test checks element text colors across PK, PK+FK, FK, plain, binary, `NULL`, `DEFAULT`, and loading cells; live Postgres and MariaDB window tests verify nullable FK rows keep their `NULL` token alongside colored key values.

F5b findings, 2026-12-15 (`f5b-key-cell-colors` branch, headless Linux VM, Postgres 17.12 and MariaDB 11.8.10 in Docker):

- Cell coloring: `ColumnKey::header_color` was renamed to `ColumnKey::color` so `th_bg`, `render_th`, and cell value helpers share one mapping (`Primary | PrimaryAndForeign` -> `palette.warning`, `Foreign` -> `cx.theme().info`, `Plain` -> `None`). `render_text_value` and `render_bytes_hex` apply `key.color(&palette, fk_color)`, while `token_div` (`NULL` / `DEFAULT`), `render_loading_value`, and `render_bytes_size` keep `palette.muted` colors so sentinel tokens remain distinguishable from user strings. `F5`'s 10% header background tint and header label color stay unchanged for the A/B comparison.
- Tests: added unit test `key_cell_value_elements_color_pk_and_fk_while_keeping_tokens_muted` in `app/src/table_browser/grid.rs` (asserting `.style().text.color` directly because GPUI's `TestAppContext` exposes painted quads/underlines and text strings, not glyph colors) and extended `app/tests/window/key_columns.rs` (`f5_win_child`) with a nullable `account_id` and second row `(1, 2, NULL, 'pending')` verifying all cell values and that `NULL` keeps its `"null"` token.
- Negative check: removing `.when_some(key.color(...))` in `render_text_value` failed `key_cell_value_elements_color_pk_and_fk_while_keeping_tokens_muted` (`left: None`, expected amber `Hsla`); restored afterward.
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `KRUST_LIVE=1 cargo test -p app -j 2`, and `KRUST_LIVE=1 cargo test -p krust-core` passed (**292 passed**: 49 `app` unit, 60 `window`, 137 `krust-core` unit, 4 `connections`, 5 `redis_live`, 28 `sql_conformance`, 6 `sql_query`, 2 `ssh_tunnel`, and 1/2 `update` where `reads_the_latest_release_of_a_public_repo` hit HTTP 403 on unauthenticated `api.github.com` because `GITHUB_TOKEN` is unset in this VM).
- Real app / screenshots: Windows release-binary screenshots were not captured on this headless Linux VM.

### P11: table management

- [x] Depends on: `F5` (foreign key metadata).
- [x] Change: create a table, drop a table (Production asks with a typed confirmation), rename it. Manage columns: add, edit (name, type, nullable, default, comment) and remove. Add and remove foreign keys and indexes. Every change previews its DDL in a review dialog before it runs, like Review & apply. (`P11a` compiles and applies every one of these changes in `core`; the tab, the review dialog and the typed confirmation are `P11b`, verified in "P11b findings".)
- [x] Change: DDL compiles through the dialect, with identifiers through its quoting function and no user value inside a SQL string except where DDL has no parameters (defaults and comments are escaped by the dialect, with tests that include injection attempts).
- [x] Live: the conformance suite creates a scratch table, alters it in each way and drops it, on both stores.
- [x] Design approved by the operator, 2026-12-15 (canvas row "P11 v2: Structure tab for big tables", frames `P11 v2 / 1 Columns`, `P11 v2 / 2 Foreign keys and relations`, `P11 v2 / 3 Add foreign key`). The `P11 / B Dialog` and `P11 / C Side panel` frames were rejected.
  - A "Data | Structure" switch in each table tab. Structure has a left menu: Columns, Indexes, Foreign keys, Used by other tables, each with its count, each section using the whole pane so nothing sits under a long column list.
  - One filter box in the tab's top bar (Ctrl F) filters whichever section is open, with "Keys only" and "Changed" toggles and "Add column" beside it. Lists are virtual like the data grid, so tables with hundreds of columns stay fast.
  - Columns list: Name, Type, Can be empty, Default, Key, Comment. Edits happen in place and are drafts (edited row tinted orange, new row green) until Review SQL in the top bar shows the DDL.
  - Foreign keys: two aligned tables. "Points to other tables": this table's column, their table . column, "If that row is deleted", "If its key changes" (superseded 2026-12-17 by the UI rules in `AGENTS.md`: `ON DELETE` / `ON UPDATE` with `CASCADE`, `RESTRICT`, …; was: plain words, not CASCADE / RESTRICT), Open (opens that table's Structure tab). "Used by other tables": the reverse, read only. No relation map.
  - Long names are cut in the middle (start and end stay readable), hovering shows the full name and target, and column widths drag like the data grid.
  - Add foreign key: an inline card with our column (and type), their table (search across all databases; a table whose name matches the column and whose key has the same type is suggested first, a type mismatch is flagged), their column (defaults to their primary key), and the two rules. Before the key is added, krust counts rows whose value has no match in the other table and shows "N rows ... Show the N rows" in the card's footer. The count runs automatically; on a Production connection it waits for a "Check data" click.
  - A new table opens as a "New table" tab in Structure with one `id` column; nothing is created until Review SQL.
  - Delete and rename go through right-click (F4b menus): on a column row Rename, Move, Delete column; on a table in the sidebar Rename table, Delete table. A deleted column stays struck through in red until Review SQL. On Production, deleting a table asks for its typed name.
  - Column reorder only where the engine supports it: MariaDB (`MODIFY ... AFTER`, a table rewrite, shown with a warning in the review). Postgres has no reorder at all, so no Move item there.
  - No explanatory notes in the UI; controls must speak for themselves.
  - Columns list unfiltered shows every column and fills the pane down to the status bar (virtual list, 28 px rows).
  - Review SQL dialog (canvas `P11 v2 / 4`): one card per change with Undo, collapsible "SQL that will run" with Copy SQL, Cancel / Apply N changes. "Run as one transaction" shows on Postgres only; MariaDB says changes run one at a time. Production asks for a typed name only on deletes, not on other applies. An unchecked foreign key on Production keeps its warning and "Check data" link but does not block Apply (the database rejects a bad key anyway).
  - New table tab (canvas `P11 v2 / 5`): Name input, schema picker, Add column, Discard, Review SQL; Data is disabled until the table exists.
- [x] Build approved by the operator, 2026-12-16. Two PRs: first the DDL compiler in `core` with the live conformance tests on both stores, then the Structure tab UI on top of it.
- [x] Follow-ups before `0.4.0` (`structure-followups`), verified in "P11 follow-ups findings": composite foreign keys in the Add foreign key card, a rename carrying into drafted indexes and keys, a Postgres type change converting existing values (`USING` only when needed), and a 5 s lock timeout for structure changes on both stores.
- [x] Later, separate PR (operator, 2026-12-15): Ctrl P quick open also searches column names (built on `tier-1-quick-wins`, commit `199548c`).

#### P11a findings, 2026-12-16

Built on the `p11a-ddl` branch, on a headless Linux VM with Postgres 17.12 and MariaDB 11.8.10 in Docker. This is the `core` half of `P11`: no UI.

- **Reading the structure** (`core/src/sql/mod.rs`, both drivers):
  - `ForeignKey { name, columns: Vec<ForeignKeyColumn { column, referenced_column }>, referenced_table, on_delete, on_update }` is one entry per constraint, its columns in key order. `F5`'s one entry per column is gone; the grid's `FK` tag and hint read the column pairs.
  - `ReferentialAction`: `NoAction`, `Restrict`, `Cascade`, `SetNull`, `SetDefault`. The Structure tab words them ("If that row is deleted").
  - `SqlDriver::referenced_by(table)` returns `ReferencingKey { table, key }` for "Used by other tables": keys in other tables that point at this one. A table's keys to itself are left out. It is separate from `describe` because on MariaDB it reads every table's keys.
  - `ColumnInfo.default` is `Option<ColumnDefault>`: `Value(text)` is what the Structure tab writes, `Expression(sql)` is what the catalog returns, and `AutoIncrement` is a Postgres identity column or MariaDB `AUTO_INCREMENT`. Before, MariaDB's was the text `auto_increment` and a Postgres identity column had no default. The grid hint reads as before.
  - MariaDB only: `ColumnInfo.collation` (only when it differs from the table's) and `ColumnInfo.on_update`.
  - `IndexInfo.constraint`: the index belongs to a primary key, unique or exclusion constraint, so Postgres drops it as a constraint. Indexes and column comments were already read.
- **Changing the structure** (`core/src/sql/ddl/`):
  - `SchemaChange` is one card in Review SQL: `CreateTable { columns, primary_key }`, `DropTable`, `RenameTable { to }`, `AddColumn`, `AlterColumn { from, to }`, `DropColumn`, `MoveColumn { column, after }`, `AddForeignKey`, `DropForeignKey`, `AddIndex { name, columns, unique }`, `DropIndex`. `deletes_data()` is true for `DropTable` and `DropColumn`, the two that ask for the typed name on Production.
  - `ColumnDef { name, data_type, nullable, default, comment, collation, on_update }`, made from a read column with `ColumnDef::from(&ColumnInfo)`.
  - `Dialect::schema_change(table, change)` returns `ChangeSql { statements, warnings }` or a `DdlError`:
    - `DdlWarning::MayRewriteTable` on a MariaDB move.
    - `DdlError::CannotMoveColumns` on Postgres.
    - `DdlError::UnsupportedRule` for `SET DEFAULT` on MariaDB.
    - `DdlError::NotSelfContained { column, text }` for a type or expression that could leave its clause.
  - What each store offers: `Dialect::transactional_ddl()` (Postgres, "Run as one transaction"), `Dialect::moves_columns()` (MariaDB, the Move item), `Dialect::referential_actions()` (the rules each store keeps).
  - `SqlDriver::apply_ddl(statements)`: Postgres runs them in one transaction; MariaDB commits each as it runs. After a lost connection the reconnecting driver does not retry and says "the structure changes may not have been applied: refresh to check".
- **No SQL from user text**:
  - Names go through `quote_ident` and `quote_table`.
  - A default value and a comment become string literals. Postgres doubles `'`, and writes `E'…'` with `\` doubled when the text holds a backslash, as libpq's `PQescapeLiteral` does. MariaDB doubles `'` and `\`, and writes NUL as `\0`.
  - A type, a default expression and an `ON UPDATE` expression are SQL that krust cannot quote. Each must be self-contained under every way the server may read quotes: Postgres with `standard_conforming_strings` on and off, MariaDB with and without `NO_BACKSLASH_ESCAPES`, and with `ANSI_QUOTES`. No `;`, comment, `$` (Postgres), `#` (MariaDB), or comma or closing bracket outside its own brackets, and nothing left open. Text such as `'\'' , DROP COLUMN x , '\''` is two strings to one reading and a second action to another.
  - `apply_ddl` sends each statement through the extended protocol (Postgres) or as a prepared statement (MariaDB), which take one statement, so a mistake in that check still cannot start a second statement. Through `mysql_async`'s text protocol, MariaDB ran two `CREATE TABLE`s from one string.
- **Per-store differences**, measured on the dev stores:
  - Postgres edits a column with one `ALTER TABLE` holding only the parts that changed, in order: drop the identity or default, type, `NULL`, then the new identity or default. A comment change follows, and a rename comes last so the statements before it use the old name.
  - Postgres refuses a text to number type change without `USING` ("cannot be cast automatically", 42804), even on an empty table. krust writes no `USING`, because an explicit cast to `varchar(n)` cuts text without an error.
  - MariaDB edits a column with `CHANGE COLUMN old <whole definition>`. `MODIFY` or `CHANGE` without `COLLATE` resets the column to the table's collation, and without `ON UPDATE` drops it, so `describe` reads both and the edit writes them back. It does the same with a generated column's expression, `INVISIBLE` and the column's own `CHECK` (since `F14`): without its expression, a `STORED` column becomes a plain one without an error, and only a `VIRTUAL` one is refused (error 1907).
  - MariaDB needs a default expression in parentheses (`DEFAULT 1 + 1` is a syntax error) and reads it back simplified (`(0)` as `0`).
  - MariaDB moves a column with `MODIFY COLUMN <definition> FIRST` or `AFTER x`. On 11.8 it ran with `ALGORITHM=INSTANT`, so the "table rewrite" in the approved design is not what MariaDB 10.4+ does (MySQL rebuilds the table). The warning is named `MayRewriteTable`; the review's words for it are open.
  - MariaDB takes `SET DEFAULT` rules without an error and stores `RESTRICT`. A rule left out reads as `NO ACTION` on Postgres and `RESTRICT` on MariaDB. InnoDB refuses `SET NULL` on a `NOT NULL` column.
  - MariaDB keeps the index InnoDB made for a foreign key after the key is dropped.
  - `RENAME TO` names the schema on MariaDB; a bare name moves the table to the session's database.
  - MariaDB's `information_schema.columns.extra` lists attributes with a comma between them, such as `auto_increment, INVISIBLE` or `on update current_timestamp(), INVISIBLE`. The others are `VIRTUAL GENERATED`, `STORED GENERATED` and `WITHOUT SYSTEM VERSIONING`.
- **Tests**:
  - 16 unit tests in `core/src/sql/ddl/tests.rs`: SQL for every change on both dialects; names with quotes, backticks and `; DROP TABLE`; nine nasty values (quotes, backslashes, `\'`, `*/`, `--`, `#`, `$$`, `;`, NUL, line breaks) decoded back from each literal under each reading; types and expressions that pass or fail the self-contained check, including texts that only one reading splits.
  - 13 live tests in `core/tests/ddl_conformance.rs`, 6 on each store and 1 on MariaDB only, each on scratch tables it drops even when it fails:
    1. `create_alter_and_drop_a_table`: a table named with `"`, a backtick and `; DROP TABLE type_matrix; --`, a column named with `"` and a backtick, and a default and comment holding quotes, backslashes, `;`, `--` and `*/`. Adds, edits (rename, type, default, comment, `NULL`) and drops columns, renames and drops the table, and reads names, types, comments and the inserted default back. `type_matrix` is still there.
    2. `defaults_identity_and_type_change_together`: a column becomes an identity (`AUTO_INCREMENT`) and back, and a type and default change in one edit.
    3. `foreign_keys_and_indexes_come_and_go`: an index, a unique constraint and a foreign key, read back by `describe` and `referenced_by`, then dropped.
    4. `every_offered_rule_reads_back`: a key with each rule in `referential_actions`.
    5. `a_failed_change_set_undoes_what_it_can`: Postgres keeps nothing, MariaDB keeps the first change.
    6. `one_statement_cannot_carry_another`: two `CREATE TABLE`s in one string fail, and neither table exists.
    7. `mariadb_column_edits_keep_collation_and_on_update_and_move_columns`.
  - `core/tests/sql_conformance.rs` (28, as before): the `F5` key test now reads names, rules, a composite key and a key to the same table, and `referenced_by`. The catalog test reads `IndexInfo.constraint`, and the apply test reads a `serial` default as `nextval(…)` on Postgres and `AutoIncrement` on MariaDB.
- **Negative checks**, each restored afterwards:
  - Unit:
    - Postgres literals without `E`, and backslashes not doubled: both literal tests failed.
    - Quotes not doubled: 4 tests failed.
    - One reading per dialect, a `)` allowed outside brackets, or no `ANSI_QUOTES` reading: `types_and_expressions_must_be_self_contained` failed.
    - The check skipped: `a_column_that_could_leave_its_clause_does_not_compile` failed.
    - `SET DEFAULT` allowed on MariaDB: `only_postgres_keeps_a_set_default_rule` failed.
  - Live:
    - Postgres committing each statement: `postgres::a_failed_change_set_undoes_what_it_can` failed.
    - Postgres sending through the simple query protocol, or MariaDB through the text protocol: `one_statement_cannot_carry_another` failed on that store.
    - MariaDB edits without `COLLATE`, or without `ON UPDATE`: the MariaDB column edit test failed.
    - Postgres reading `CASCADE` as `RESTRICT`: `postgres::foreign_keys_and_indexes_come_and_go` failed.
    - Postgres identity not read: `postgres::create_alter_and_drop_a_table` and `postgres::defaults_identity_and_type_change_together` failed.
    - Postgres `referenced_by` returning nothing: `postgres::foreign_keys_and_indexes_come_and_go` and `postgres::describe_reads_single_and_composite_foreign_keys` failed.
    - MariaDB `referenced_by` keeping a table's keys to itself: `mariadb::describe_reads_single_and_composite_foreign_keys` failed.
    - `SET DEFAULT` offered on MariaDB: `mariadb::every_offered_rule_reads_back` failed, reading `RESTRICT`.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 387 tests and 385 passed: `49` app lib, `83/84` app window, `183` core lib, `4` connections, `13` ddl_conformance, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. The 2 failures are environmental, as in `P12`: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store.
- **Open, for `P11b` and later**:
  - The Structure tab and Review SQL (`P11b`). On MariaDB, pass one change per `apply_ddl` call, so the review can say which changes ran before a failure.
  - Naming new keys and indexes. Postgres cuts names at 63 bytes and MariaDB refuses names over 64 characters.
  - The count of rows with no match before a foreign key is added (design frame 3) has no `core` query yet.
  - ~~A text to number type change on Postgres needs `USING`; offer it or show the server's error.~~ (closed by the P11 follow-ups below: krust writes `USING` only when Postgres has no assignment cast)
  - On a big table, `CREATE INDEX` blocks writes on Postgres until it ends, ~~and no lock timeout is set~~ (a 5 s lock timeout is set by the P11 follow-ups below). `CONCURRENTLY` cannot run in a transaction.
  - Not read, so not kept by an edit: Postgres column collation (a type change resets it), MariaDB invisible, compressed and system-versioned columns and column `CHECK` constraints, index order (`DESC`), partial and expression index details. A Postgres generated column's expression reads as its default; the server refuses a default change on it.
  - MariaDB warnings after DDL (`SHOW WARNINGS`) are not read. The dev server runs in strict mode.
  - On a MariaDB server with `NO_BACKSLASH_ESCAPES`, a backslash in a default or comment is written doubled and stays doubled; the string still ends where it should. The unit tests model this; it has not run live.
  - `referenced_by` on a MariaDB server with many tables is not timed.
  - After a MariaDB key is dropped, its index stays and shows under Indexes.

#### P11b findings, 2026-12-16

Built on the `p11b-structure` branch, stacked on `p11a-ddl` (part 1 is not merged yet), on a headless Linux VM with Postgres 17.12 and MariaDB 11.8.10 in Docker. This is the Structure tab on top of `P11a`'s `core` API.

- **The tab** (`app/src/table_browser/structure/`): each table tab has a "Data | Structure" switch. Structure has a left menu (Columns, Indexes, Foreign keys, Used by other tables, each with its count), one filter box (Ctrl F) with "Keys only" (Columns) and "Changed", and virtual 28 px lists (gpui-kit `DataTable`). Long names are cut in the middle with the full text on hover; column widths drag. "Foreign keys" shows "Points to other tables" over "Used by other tables", with the rules in plain words and an "Open ↗" that opens that table's tab in Structure.
- **Drafts**: `core/src/sql/ddl/draft.rs` holds the pending changes of one table as cards (`Draft`, `Card`, `Pending`). A column the table has is keyed by the name it was read with (`ColumnKey::Read`), a new one by its card (`ColumnKey::New`), so edits follow a column through a rename; there is at most one change card per column. `Draft::changes` lists the `SchemaChange`s in the order they run (key and index deletes first, adds last). A new table is one `CREATE TABLE` card with every column, then its index and key cards.
- **Columns**: double-click a name, type, default or comment to edit it in place; double-click "Can be empty" flips it. "Add column" adds `column_N` (`text` on Postgres, `varchar(255)` on MariaDB) and opens its name. Right-click: Rename, Can be empty, Primary key (new table only), Move (MariaDB and new tables; Postgres has no reorder), Delete column, or Undo delete. Edited rows are tinted orange with "was …" beside the changed value, new rows green, deleted rows struck through in red. A default is typed as it reads: `'text'` or a number is a value, `now()` is SQL, `Next number` numbers new rows, empty is none.
- **Indexes**: "Add index" opens a card with the name (`<table>_<columns>_idx`, `_key` when Unique, until the user types one), the columns in the order they are picked, and Unique. Right-click deletes an index or undoes the delete; the primary key's index has no Delete.
- **Foreign keys**: "Add foreign key" opens the inline card: our column with its type, their table searched across every schema the connection lists (tables whose name the column names come first, a same-type key before a different one, marked with a spark), their column (their primary key unless picked), and the two rules from the dialect's list in plain words. A type difference shows "Types differ: integer and bigint". As soon as both ends are picked the card counts the rows whose value has no match (`SqlDriver::count_unmatched`, new in `core`) and shows "Checked just now: N rows have no match in <table>" with "Show the N rows ↗", which opens a query tab with `Dialect::select_unmatched`. On Production the count waits for "Check data", in the card and on the Review SQL card ("Not checked yet: Production rows are checked only when you ask."), and never blocks Apply. A new or renamed column, or a new table, has nothing to count yet and shows nothing. The key is named `<table>_<column>_fkey`. Right-click deletes a key or undoes the delete.
- **Review SQL** (`structure/review.rs`): one card per change with Undo, a collapsible "SQL that will run" with Copy SQL, Cancel and "Apply N changes". Postgres shows "Run as one transaction" (on by default) and wraps the statements in `BEGIN`/`COMMIT`; a failure says "Nothing was changed: the transaction rolled back." MariaDB says "MariaDB runs these changes one at a time.", calls `apply_ddl` once per card, stops at the first failure, says "Applied N of M changes, then stopped.", outlines the failing card in red, and the cards that ran leave the draft. On Production a change that deletes data (Delete column, Delete table) asks for the table's typed name; other changes apply at once. `DdlWarning::MayRewriteTable` (a MariaDB move) reads "Older MariaDB versions rebuild the table for this." because 11.8 moved the column instantly (`P11a`), so the review does not claim a rewrite.
- **After an apply** the tab reads the table again, keeps the drafts that still fit, and the sidebar reads the schema again. The Data view goes on in the new columns with its pending changes (since 2027-01-01; it was built anew before, which dropped them).
- **New table**: right-click a schema, or its Tables group, for "New table". The tab opens in Structure with `id bigint`, "Next number", primary key; a name box and an "in <schema>" picker sit in the top bar; Data is off and Review SQL waits for a name. Once `CREATE TABLE` runs the tab becomes the table's tab (`TabTarget::NewTable` → `TabTarget::Table`) and the workspace keeps it. The workspace (`P12`) skips a New table tab until then.
- **Rename and delete a table**: a table row's right-click menu adds "Rename table" and "Delete table", both through Review SQL (the rename has a "New name" box). Open tabs of a renamed table follow it and read it again, with their pending changes (since 2027-01-01); a deleted table's tabs close; the tree reads the schema again; the workspace is saved.
- **Tests**: `app/tests/window/structure.rs`, 16 window tests, all live, each on scratch tables of its own: lists, counts, filter, Keys only, rule words, Open, Used by (both stores); add a column, edit one (rename, type, can be empty, default), delete one, Review SQL's SQL, Undo removes a card, apply, Data follows (both stores); a failed Postgres apply rolls back all, a failed MariaDB apply says which ran; a Production column delete waits for the typed name; add and delete indexes (both stores); add a key with the no-match count, the server refusing it, applying it once the row is gone, deleting it, and "Show the 1 row" running in a query tab (both stores); a Production key checked only on "Check data", not blocking Apply; create a table with a column and an index from a New table tab, the tab and workspace following (both stores); rename then delete a table from the tree on Production with the typed name, the tab following and closing (both stores). `core`: 8 draft unit tests, 1 unit test for the no-match SQL, and `rows_without_a_match_are_counted_before_a_key_is_added` live on both stores (`ddl_conformance` now 15). `app` lib: 3 unit tests for defaults, new names and table suggestions.
- **Negative checks** (each fix removed, the test seen failing, the fix put back):
  - `count_unmatched` with `OR NOT EXISTS`: the core test failed on both stores (5 counted, 2 expected); with the `IS NOT NULL` guard dropped: failed on both (3, 2).
  - Review running every card alone on Postgres: `a_failed_postgres_apply_changes_nothing` failed (2 cards left, 3 expected, since the delete had run).
  - The Production typed name off: `a_production_delete_waits_for_the_typed_table_name` failed.
  - Undo doing nothing: `column_drafts_review_undo_and_apply` failed on the card list.
  - Drafted indexes left out of the list: `indexes_are_added_and_deleted` failed; drafted keys left out: `foreign_keys_are_checked_added_and_deleted` failed.
  - The Production count running at once: `a_production_key_is_checked_only_when_asked` failed ("Checked just now: 1 row …" for "Not checked yet").
  - The tab not following a create or a rename: `a_new_table_is_created_from_its_tab` and `a_table_is_renamed_and_deleted_from_the_tree` failed on the tab titles.
- **Real app**: run on Xvfb with `KRUST_CONFIG_DIR` in a temp folder against the dev Postgres, on demo tables created and dropped for it. It showed five things the tests did not, all fixed: an edited value lost its room to "was …", a number default read back quoted (`'0'`), "Open ↗" sat above the row's middle, the table search results were centred buttons, and the new-row tint was too faint. Screenshots: `docs/screens/p11b-columns-drafts.png`, `p11b-foreign-keys.png`, `p11b-add-foreign-key.png`, `p11b-review-sql.png`, `p11b-new-table.png`.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 417 tests and 415 passed: `52` app lib, `99/100` app window, `192` core lib, `4` connections, `15` ddl_conformance, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. The 2 failures are environmental, as in `P12` and `P11a`: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store.
- **For the operator**:
  - The typed name on Production is the table's name, asked for a column delete as well as a table delete (both delete data), and not for anything else. Say if a column delete should apply without it.
  - The MariaDB move warning reads "Older MariaDB versions rebuild the table for this." Say if you would rather show nothing on 11.x.
  - A number default (`0`) is kept as a value and written quoted (`DEFAULT '0'`), which both stores cast; an expression such as `now()` goes in as SQL.
- **Open**:
  - ~~Add foreign key offers one column; a composite key cannot be added from the card (it reads and deletes fine).~~ (closed by the P11 follow-ups below)
  - ~~Renaming a new column does not rename it inside a drafted index or key that names it; the server then refuses the index or key.~~ (closed by the P11 follow-ups below)
  - "Delete table" from the tree drops drafts open in that table's tab without asking. "Rename table" did too, and keeps them since 2027-01-01.
  - The New table name box does not always have the keyboard when the tab opens; click it.
  - Long lines in the SQL preview are cut at the dialog's edge; Copy SQL copies them whole.
  - At 1440 px with the sidebar open, Comment, the last column of the Columns list, is past the right edge; scroll or narrow the other columns.
  - From `P11a`, still open: ~~`USING` for a text to number change on Postgres (the server's error shows), no lock timeout for `CREATE INDEX` on a big table~~ (both closed by the P11 follow-ups below), MariaDB `SHOW WARNINGS` not read, and a dropped MariaDB key's index stays under Indexes.
  - Later, separate PR: Ctrl P searching column names.

#### P11 follow-ups findings, 2026-12-16

Built on the `structure-followups` branch from `main` at `50dc104` (after PR #41 and PR #42), on a headless Linux VM with Postgres 17.12 and MariaDB 11.8.10 in Docker. It closes four open items of `P11a` and `P11b` before `0.4.0`.

- **A drafted index or key follows a rename** (`core/src/sql/ddl/draft.rs`):
  - Cause: `Pending::AddIndex` and `Pending::AddForeignKey` held the column names they were drafted with. Renaming a new column left them naming a column that does not exist, and the server refused the index or key.
  - Change: they hold draft keys, as `MoveColumn` already did: `AddIndex { name, columns: Vec<ColumnKey>, unique }` and `AddForeignKey(NewForeignKey { name, columns: Vec<(ColumnKey, String)>, referenced_table, on_delete, on_update })`, where each pair is our column's key and their column's name. Names are looked up only when the changes are listed (`Draft::changes`, `Draft::added_indexes`, `Draft::added_keys`), so a draft cannot keep an old name.
  - Deleting a column, or undoing its Add column card, also removes the drafted indexes, keys and moves that name it.
  - After a partial apply (MariaDB runs one card at a time), the cards that are left point at the columns as the table now has them: an added column becomes `Read(name)`, and a renamed one `Read(new name)`.
- **Composite foreign keys** (`app/src/table_browser/structure/add_key.rs`):
  - The approved card now holds column pairs: Our column → Their table, Their column, and the two rules. There is always at least one pair.
  - Picking a table whose primary key has several columns makes one pair per key column, with their columns in key order. Our column is filled in where one has the same name.
  - "Add column pair" adds a pair. With two or more pairs, each has a remove button ("Remove this pair").
  - The no-match count runs once every pair has both columns. `count_unmatched` already took several columns: a row with a `NULL` in any key column is not checked, as the key does not check it.
  - A type difference shows on its own pair: "Types differ: integer and bigint" with one pair, "Types differ: zone_id integer and id bigint" with several.
  - The key is named `<table>_<our columns>_fkey`. Review SQL and the list show `zone_id, region  →  zones . (id, region)`.
- **A Postgres type change converts the values** (`SqlDriver::type_cast`, `SchemaChange::AlterColumn { from, to, cast }`):
  - Decision: write `USING "col"::type` only when Postgres has no assignment cast for the change. The cast names the type without its modifier, so the column's own assignment still checks the length.
  - How krust asks: `ALTER COLUMN TYPE` without `USING` and `EXECUTE`'s parameters both convert with assignment coercion. So `PREPARE krust_type_cast (<new type>) AS SELECT $1`, then `EXECUTE krust_type_cast (NULL::<old type>)`, fails with 42804 exactly when the change would. The types are named by `format_type(oid, -1)`, for example `integer`, `character varying` or `"bit"`. MariaDB converts on its own, so `type_cast` answers `None` there.
  - Measured on Postgres 17.12:
    - text → integer fails with 42804 without `USING`. integer → bigint and text → varchar(5) have assignment casts, so no `USING` is written.
    - An explicit cast with the modifier cuts data without an error: `USING b::varchar(5)` stored `abcde` from `abcdefgh`, and `USING a::bit(3)` stored `101` from `10101`.
    - Without the modifier nothing is cut. text → varchar(5) fails with "value too long for type character varying(5)" (22001). `USING a::"bit"` into `bit(3)` fails with "bit string length 5 does not match type bit(3)" (22026).
    - A value that is not a number fails the whole change with the server's "invalid input syntax for type integer: "x2"" (22P02), and the transaction rolls back.
  - Review SQL asks once when it opens, once for each different type change, and keeps Apply off until the answer arrives ("Checking how values convert…"). The card then says "Existing values are converted to integer", and the SQL shows `ALTER COLUMN "qty" TYPE integer USING "qty"::integer`.
  - MariaDB, measured on 11.8.10 with the dev server's `sql_mode` (`STRICT_TRANS_TABLES,ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_CREATE_USER,NO_ENGINE_SUBSTITUTION`, the same for the session and global):
    - `x2` in a `varchar` → `int` fails with 1292 "Truncated incorrect INTEGER value: 'x2'".
    - A value too long for `varchar(5)` fails with 1265 "Data truncated for column 'b' at row 1".
    - In both cases the table is unchanged, and good values convert.
    - With `sql_mode=''`, the same changes succeed with only warnings: `x2` becomes `0`, and `abcdefgh` becomes `abcde`. krust does not change `sql_mode`.
- **Lock timeout for structure changes** (`DDL_LOCK_TIMEOUT`, 5 s; `SqlError::LockTimeout`):
  - Why: a change that waits for an exclusive lock makes every later read and write of the table wait behind it. The timeout bounds the wait, not the work: a change that gets its lock runs to its end.
  - Postgres: `apply_ddl` runs `SET LOCAL lock_timeout = '5s'` as the first statement of its transaction, so the setting ends with the transaction.
  - MariaDB: `apply_ddl` reads `@@SESSION.lock_wait_timeout`, sets it to 5, runs the statements, and then sets it back (86400 on the dev server), also after a failure.
  - A wait over 5 s (Postgres 55P03, MariaDB 1205) becomes `SqlError::LockTimeout`. Review SQL says "Nothing was changed: the transaction rolled back. The table is busy: another session holds a lock on it, so the change stopped after waiting 5 seconds." On MariaDB it starts "Nothing was changed." instead. Review now also starts other errors that are not the server's own, such as a lost connection, with a capital letter and ends them with a period.
  - Measured with a second session holding the table (`BEGIN; SELECT * FROM t`): an added column gave up after 5.002 s on Postgres and 5.004 s on MariaDB. Without the timeout, both were still waiting when the test's 30 s guard ended them.
  - Index builds, measured on 2,000,000-row scratch tables with an index on a `varchar(40)` column of md5 text:
    - Postgres: `CREATE INDEX` took 2.12 s. An `INSERT` started 0.2 s into the build waited 1.93 s, until the build ended. The lock timeout does not change this, because the build already holds its lock and is not waiting for one.
    - MariaDB: `CREATE INDEX` took 2.10 s on its own. During the build, 300 single-row `INSERT`s each took at most 2 ms. With `ALGORITHM=INPLACE, LOCK=NONE` each took at most 1 ms. With `LOCK=SHARED`, one waited 1.98 s, which shows the measurement catches a block.
    - InnoDB already builds a secondary index online by default, so krust does not add the clause. It would only turn the rare build that needs a table copy into an error.
- **Tests**:
  - `core` unit tests, 196 (was 192):
    - `a_rename_carries_into_drafted_indexes_and_keys`
    - `deleting_a_column_takes_the_indexes_and_keys_that_name_it`
    - `what_is_left_after_a_partial_apply_names_the_columns_as_they_are`
    - `a_type_change_casts_values_only_when_told_to`
  - `ddl_conformance`, 19 (was 15), each new test on both stores:
    - `a_type_change_converts_every_value_or_none`: the probe's answers; a bad number and a too-long value fail with the server's code and leave every row as it was; after the row is fixed the change converts, with `USING` only on Postgres. On MariaDB it also asserts that `STRICT_TRANS_TABLES` is set.
    - `a_change_waiting_on_a_held_lock_gives_up`: a held table; `LockTimeout` after 5 to 7 s; the session's own timeout read back unchanged; the change goes through once the table is free.
  - Window tests in `structure.rs`, 23 (was 16):
    - `a_rename_carries_into_drafted_indexes_and_keys` (both stores): an index on a new column and an existing one, and a key from the new column. Both columns are renamed, and the lists, Review SQL and the applied table show the new names.
    - `a_composite_key_is_checked_and_added` (both stores): a two-column primary key fills two pairs and counts 1 row without a match, leaving out a row with a `NULL`. A type difference shows on its pair. A third pair is added and removed. The card in Review SQL is checked, and the key applies and reads back with both pairs.
    - `a_text_column_becomes_a_number_or_nothing_changes` (Postgres): the card says the values are converted and the SQL has `USING`. `x2` rolls the change back with the server's message. Once the row is fixed, the change converts every value.
    - `a_change_to_a_busy_table_gives_up` (both stores): the exact message with a second session holding the table, then the apply goes through once that session ends.
- **Negative checks**, each fix removed, the test seen failing, and the fix put back:
  - Rename carry: with the `main` draft model and Structure files, both window rename tests failed, because the index list still read `tag, name` instead of `zone_id, title`. Names that ignore a rename failed the rename unit test. A delete that keeps the indexes and keys failed `deleting_a_column_takes_the_indexes_and_keys_that_name_it`. `applied` without re-keying failed `a_new_table_is_one_create_with_every_column_and_its_key` and `what_is_left_after_a_partial_apply_names_the_columns_as_they_are`.
  - Composite: a key built from the first pair only, and a type check on the first pair only, each failed both composite window tests.
  - Type change:
    - Review not filling in the cast failed `a_text_column_becomes_a_number_or_nothing_changes`.
    - A probe that answers the type with its modifier failed `postgres::a_type_change_converts_every_value_or_none` at the probe's answer. With that assertion skipped, the change applied `TYPE bit(3) USING "bits"::bit(3)` and cut the value, and the test failed with "expected a server error, got Ok(…)".
    - A compiler that ignores the cast failed the unit test and the Postgres live test.
  - Lock timeout:
    - No `SET LOCAL` on Postgres and no session `lock_wait_timeout` on MariaDB: both conformance tests hit the 30 s guard. Both window tests were still waiting when their 20 s wait ran out.
    - Errors not mapped: the conformance tests got `Server { code: "55P03", message: "canceling statement due to lock timeout" }` and `Server { code: "1205", message: "Lock wait timeout exceeded; try restarting transaction" }`.
    - The MariaDB session value not put back: the conformance test read `5` for `86400`.
    - Review without the capital letter: the Postgres window test failed on "… rolled back. the table is busy …".
- **Real app** (Xvfb, `KRUST_CONFIG_DIR` in a temp folder, a throwaway Secret Service keyring, and demo tables `p11c_warehouses` (key `id, region`) and `p11c_shipments`, created and dropped):
  - Picking `warehouse_id`, then `p11c_warehouses`, made two pairs (`warehouse_id → id`, `region → region`) and counted 1 row without a match, the `(3, us)` row (`docs/screens/p11c-composite-key.png`).
  - Review SQL showed `warehouse_id, region → p11c_warehouses . (id, region)`, and Apply failed with the server's 23503 message and rolled back.
  - After `psql` fixed the row, Apply added the key and the list read it back.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 435 tests and 433 passed: `53` app lib, `108/109` app window, `196` core lib, `4` connections, `19` ddl_conformance, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. The 2 failures are environmental, as in `P11b`: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store.
- **Open**:
  - The name of a drafted index or key is made when it is drafted and keeps the old column name after a rename. The name is still valid; type another one to change it.
  - On a MariaDB server without strict mode, a type change turns a bad number into `0` and cuts long text with only a warning. krust does not read `SHOW WARNINGS` (from `P11a`).
  - Postgres `CREATE INDEX` blocks writes while it builds (1.93 s of 2.12 s on 2 million rows). `CONCURRENTLY` would need its own statement outside the transaction, and it cannot be rolled back with the rest.
  - "SQL that will run" and Copy SQL leave out the lock timeout that apply sets around the statements.
  - The 5 s timeout is fixed, not a setting.
  - The conversion check has run only with base types, not with domains or arrays.
  - Not changed here, waiting on the operator: the MariaDB move warning's words, the typed name for a Production column delete, asking before a tree delete drops drafts (a rename keeps them since 2027-01-01), the focus of the New table name box, and long lines in the SQL preview.

## 0.2.0 feedback

The operator ran `v0.2.0` on Windows against MariaDB 12.3.4 (`LenO Dev Audit`, including a 636-table database `lenodb_dev_audit_improvement` on a multi-database server). Their feedback is split into the PRs below (`F6` to `F10`, plus `P12`). Each PR branches from `main` and targets `main`, with ticked boxes, a findings block, and screenshots under `docs/screens/<pr>-*.png`.

### F6: 0.2.0 table browser UX and refresh shortcut

- [x] Depends on: nothing.
- [x] Shortcut: `Ctrl+R` (`Cmd+R` on macOS) refreshes any refreshable active tab (SQL table browser reloads rows via `Grid::reload`; Redis key tab reloads the key). Register in `app/src/settings/shortcuts.rs`.
- [x] Bug: moving cells with arrow keys, pressing `Delete` on a row, or other keyboard actions draw the Krust `"ring"` (`#F07A3A` in `app/src/krust-theme.json`) border around the entire `DataTable`. Remove the whole-table orange focus outline while keeping selected-cell styling clear, and audit other views (SQL editor result grid, sidebar tree, Redis key list) for the same focus-ring issue.
- [x] Bug: cell right-click menu disappears in edit mode. `Grid::render_td` (`app/src/table_browser/grid.rs`) returns `CellEditor` early before attaching `.context_menu(edit::cell_menu)`, so gpui-kit `Input`'s default menu (`Cut`, `Copy`, `Paste`, `Select All`) replaces it. Operator decision: keep `Cut / Copy / Paste / Select All` and append the cell actions (`Set NULL`, `Revert cell`, etc.) below a separator while editing.
- [x] Live: window tests covering `Ctrl+R` reload on active SQL and Redis tabs, no whole-table focus border after arrow keys or `Delete`, and cell actions present in the edit-mode context menu.

F6 findings, 2026-12-15 (`f6-table-ux-refresh` branch, headless Linux VM, Postgres 17.12, MariaDB 11.8.10, and Redis 7.4.9 in Docker):

- Active-tab refresh (`Ctrl+R` / `Cmd+R`): `Shell` binds `RefreshTab` (`ctrl-r` on Windows and Linux, `cmd-r` on macOS) and delegates through `TabBody::refresh` to `TableBrowser::reload` (`Grid::reload`) and `RedisKeyView::reload` while ignoring no-op tabs (`Query`, `RedisConsole`) and open modal dialogs. Updated `reload-rows` and `redis-key-reload` tooltips, registered `shortcut-refresh-tab` (`Refresh tab`) in `SHORTCUTS`, increased `SettingsDialog` body height from 520 px to 552 px for 14 shortcut rows, and updated `app/tests/window/settings.rs`.
- Focus-ring removal and view audit: `DataTable` (`gpui-component`) paints a `ring`-colored border around the entire `"table"` container whenever `focus_ring_enabled && focus_handle.is_focused(window) && window.last_input_was_keyboard()`. Both `DataTable::new` call sites in `app` (`app/src/table_browser/mod.rs` and the SQL result grid in `app/src/sql_editor/mod.rs`) now call `.focus_ring(false)` via `FocusableExt`, while cell selection styling stays unchanged. Audited other container views: `Editor` already sets `.focus_bordered(false)` inside `gpui-component`, and `ObjectTree`, `RedisKeyTree`, and `QuickOpen` render rows directly with `uniform_list`.
- Edit-mode context menu: `Input::context_menu` uses `NativeMenu` (which is a no-op in headless Windows tests when HWND is absent and differs visually from Krust's `PopupMenu`). Instead, `Grid::begin_edit` disables `InputState`'s native menu with `.context_menu(false)` so right-clicks bubble to `CellEditor`'s `"cell-editor"` `.context_menu(...)`, and `InputEvent::Blur` guards with `!input.read(cx).has_selection_focus(window, cx)` alongside `gpui-base`'s `is_context_menu_open` check so opening the menu does not commit and close the inline editor. `editor_menu` attaches `.action_context(input.focus_handle(cx))`, appends `Cut`, `Copy`, `Paste`, and `Select All` using `input.read(cx).context_menu_capabilities()`, adds a separator, and shares `append_cell_actions` with `cell_menu` (routing `Set NULL` and `Use default` through `Grid::write_editor`, closing the editor on `Revert cell`, and refocusing the grid on `Delete row` / `Remove new row`). Removed the dead `CellAction` type alias after factoring the generic `menu_item` helper.
- Tests: 4 new live window tests in `app/tests/window/table_ux.rs` (`ctrl_r_refreshes_active_sql_table_tab`, `ctrl_r_refreshes_active_redis_key_tab` on scratch DB 11, `arrow_keys_and_delete_do_not_draw_orange_focus_ring_around_table` checking painted quads, and `cell_editor_context_menu_keeps_text_and_cell_actions` verifying text + cell items, keeping editor open across `Copy`, and applying `Set NULL`), plus updated `settings::shortcuts` unit tests and `app/tests/window/settings.rs`.
- Negative checks: removing `RefreshTab`'s `.on_action` failed both `ctrl_r_` tests; removing `.focus_ring(false)` in `table_browser/mod.rs` failed `arrow_keys_and_delete_do_not_draw_orange_focus_ring_around_table`; removing `.context_menu(...)` on `CellEditor` failed `cell_editor_context_menu_keeps_text_and_cell_actions`. Each was restored afterward.
- Checks: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` passed **295 tests** (48 `app` unit, 64 `window`, 137 `krust-core` unit, 4 `connections`, 5 `redis_live`, 28 `sql_conformance`, 6 `sql_query`, 2 `ssh_tunnel`, and 1/2 `update` where `reads_the_latest_release_of_a_public_repo` hit HTTP 403 on unauthenticated `api.github.com` with `GITHUB_TOKEN` unset).
- Real app / screenshots: Windows release-binary screenshots were not captured on this headless Linux VM.

### F7: grid copy, multi-cell selection, and paste

- [ ] Depends on: `P6`.
- [ ] Bug: single-cell `Ctrl+C` fails on the real Windows build when a cell is selected (not editing). A cause is fixed (2026-12-25), to confirm on Windows:
  - Found by driving the real app on Linux (Xvfb): a click on the tab, on the open table in the sidebar, or on a blank part of the window left the cell drawn as selected but moved the keyboard to the shell. `Ctrl+C` then did nothing. The shell now hands the keyboard to the rows of the shown table (`Shell::focus_shown`). Structure lists get it too.
  - Copying a selected row number emptied the clipboard; it now copies the row.
  - Negative check: without the fix `ctrl_c_copies_after_clicks_outside_the_grid` fails.
  - If it still fails on Windows: gpui's Windows backend opens the clipboard once and only logs when another app holds it (`gpui-pre-windows/src/clipboard.rs`, `ClipboardGuard::open`). Read in the code, not seen happen.
- [x] Change: row copy & context menu. Selecting or clicking the `#` row-number column currently selects `Cell(row, 0)` where `cell_text` returns `""`; support selecting and copying whole rows, and add `Copy`, `Copy row`, and `Paste` items to the cell right-click menu.
- [x] Change: multi-cell and multi-row ("block") selection. Support drag, `Shift+click`, and `Shift+arrow` rectangular cell ranges and multi-row selection (beyond gpui-kit's single-cell `TableSelection`), copying as TSV.
- [x] Change: grid paste (`Ctrl+V`). Paste a single value or multi-cell/multi-row TSV block into existing cells or new rows. Operator decision: when pasted rows overflow past the bottom of the table, auto-create draft rows (`Add row`) for the extra rows.
- [x] Live: window tests covering single-cell copy, row copy, multi-cell block copy, and multi-row paste with auto-created draft rows.
- [x] Design approved by the operator, 2026-12-16 (canvas row "Grid: select, copy, paste", frames `Grid / 1 Block selected, right-click`, `Grid / 2 Rows selected`, `Grid / 3 Pasted past the last row`).
  - Block selection: an orange outlined box with a light orange fill; the selected columns' headers and the selected rows' numbers get a light orange tint. Clicking row numbers (with Shift or drag for a range) selects whole rows across all columns. The grid footer starts with "4 rows × 2 columns selected" or "3 rows selected".
  - Ctrl C copies tab-separated text without column names (pastes straight into Excel or Sheets) and shows a short "Copied N rows" message.
  - Cell right-click menu with a selection: Cut (Ctrl X), Copy (Ctrl C), Copy with column names, Paste (Ctrl V); separator; "Set N cells to NULL"; separator; "Copy N whole rows", "Delete N rows" (red). No "Copy as" submenu now; CSV, JSON and SQL INSERT copies are a later, separate PR.
  - Paste starts at the top-left selected cell and takes the clipboard's shape (like Excel), whatever the selection's shape. Columns that run past the last column are dropped and the footer says "N columns didn't fit". Pasted cells on existing rows become edited cells (orange), keyed by primary key; rows past the end of the table become new draft rows (green) whose other columns show `auto`, DEFAULT or NULL. A dashed orange outline marks the pasted block until the next selection, the footer says "Pasted 5 rows × 2 columns", and the change count includes every pasted row.

#### F7 findings, 2026-12-30 (with `F17` items 2 to 4)

Built on Linux, not checked on Windows or macOS. The Windows box above stays open.

- Shape: `selection.rs` holds one `Selection` (nothing, a block with its two corners, or a set of rows) and is pure. The table's own selected cell follows its head, so the editor, the foreign key peek and `Tab` act from there. `clip.rs` reads and writes the clipboard, `bulk.rs` holds the actions, `drag.rs` the mouse and the outline.
- The last row is the real one. A row count is often an estimate, so a paste or `Ctrl A` reads the rows it needs (`core/src/sql/browse/rows.rs`) and takes the end from the read.
- `NULL` travels in the clipboard item's metadata. Another app sees only the tab-separated text, with `NULL` as empty text. One cell copies as its bare text, without quotes.
- Limits: a copy takes up to 100,000 rows or about 256 MB, a change up to 10,000 rows, and one action reads up to 16 MB of binary values. Past them nothing happens and a message says so. The limits are choices, not measured walls. For all rows of a table whose count is an estimate, only the read finds out, so `Ctrl A`, `Ctrl C` on a huge table reads 100,000 rows before it refuses.
- Measured on Linux, release build, 10,000 rows of 4 columns: copy 62 ms, delete 59 ms, Review opens in 58 ms. A frame of `big_table` takes a median of 4.3 to 4.4 ms, against 4.1 to 4.2 ms on `main`. The test window was used, without a GPU. Not measured again after the fixes of 2026-12-31.
- Review drew every change on every frame: 3.2 s per frame for 10,000 deletes in a debug build. Past 200 changes it now draws only the ones on screen (30 ms), and compiles the SQL again only when the changes do.
- Pending edits are found by a hash of their key. Before, each painted cell and each changed row walked all of them.
- Choices where the design was silent:
  - New rows from a paste sit after the last row, as drawn. Add row and Duplicate still put theirs on top.
  - The cell the keyboard acts from keeps its own thin box inside a block. gpui-kit draws it and has no switch for it.
  - Cut on whole rows marks them for delete. Cut on cells writes `NULL` and leaves `NOT NULL` columns as they are.
  - An empty cell from a spreadsheet becomes `NULL` in a column that has no empty text (number, date, boolean, UUID, JSON, array). In a new row a `NOT NULL` one keeps its default.
  - A paste skips rows marked for delete and `NULL` for a `NOT NULL` column, and the footer counts both. Cut and Set NULL say what they left as it was.
  - The operator can change these two. A paste that starts on a new row at the top puts its other lines into more new rows there, never over the table's rows. Whole rows paste without their generated key, into new rows and over existing ones. A cut row keeps its key in the first new row it goes into, because its delete runs before that insert; over an existing row, after the cut was applied, and in a second paste it does not.
  - While whole rows are picked, `Ctrl` click on a cell takes its row. Plain keys stay on the cells and stop at the edges; before, `Home` and `Left` reached the row number, where a cut marks the whole row.
  - The menu and the footer name a number only when the grid holds every selected row. Otherwise they say "Delete rows" and "Restore rows", and each does what it says.
  - A block copied with column names pastes back into krust without them.
  - One cell keeps its longer menu (Edit cell, Revert cell, Add row and so on) with the clipboard items added. The plan's menu shows for a block or rows; Restore joins it when marked rows are selected.
  - A second click on the selected cell no longer selects its row; the row number does.
  - Reload clears the selection, because another row can take a selected one's place.
- Gotchas:
  - The grid ends the left press itself (`Grid::press`). gpui-kit's own click runs on release and would select one cell again.
  - The grid holds the first 64 bytes of a binary value. Copy, cut and duplicate read the rest by the row's primary key. When that is not possible (past 16 MB, or a row without a text key), cut and duplicate refuse, and a copy takes the start and says so; a paste skips it and the footer counts it.
  - Without a primary key the server gives no order, so rows read from two pages can repeat or miss one, as in the grid itself.
- Fixed after two code reviews, 2026-12-31. Each was reproduced by its test, which fails without the fix:
  - MariaDB stored a pasted binary value as the text of its hex form. Statements now carry bytes to both drivers (`Param::Bytes`). Hex typed or pasted after `\x` into a binary column is bytes on MariaDB too, so the open item of `P2` about typed `BLOB` edits holds only for other text.
  - A cut of a binary value over 64 bytes deleted the source and kept its start. A duplicate dropped every binary value.
  - An action could hit other rows than the picked ones: a page left the cache, and another client's insert moved the rows before it was read again. The selection still holds positions, but the pages with the ends of each picked range stay in the cache, and a page read beside a held one must meet it by primary key (`core/src/sql/browse/read.rs`). If it does not, the grid reads its rows again and clears the selection, and an action refuses. What lies between the ends of a range, or in "all rows", is what the server has there at that time.
  - A slow copy replaced the clipboard after a later cut. A waiting read ends with the next action, another selection or an editor.
  - Delete restored the rows when more were selected than the grid held. `Ctrl A` refused small results because MariaDB estimates a filter as a full scan.
  - Generated columns, and `GENERATED ALWAYS AS IDENTITY`, made the whole apply fail. `ColumnInfo` has a new field `generated`; paste, cut, Set NULL and duplicate skip those columns.
  - MariaDB prints a `FLOAT` with six digits, so 123456.789 was copied as 123457. The grid now reads and shows every digit it holds (measured on 11.8.10). `FLOAT(M,D)` is as before. The SQL editor still shows the server's text.
  - A blank cell that comes back from a spreadsheet over a `NULL` changes nothing. `Ctrl A` on no rows selects nothing, and rows that are gone do not empty the clipboard.
- In the real app, 2026-12-31: `select-many` (with moving and copying rows), `copy-cells` and `edit-rows` pass. On MariaDB two rows with binary values of 4 and 240 bytes and a `FLOAT`, copied into new rows, have the same `md5` and number on the server, and a cut row with 200 bytes kept its `id` and its bytes.
- After a paste the keyboard's own box is at the far corner of the block, so `Shift` grows it from there. `f7-pasted-past-end.png` still shows it at the first cell.
- Apply order: changes run in the order the user made them. The one exception is a new row that takes the key of a row marked for delete: it runs right after that delete. Tested on both stores.
- Open after the reviews: a row selected while its page still showed `…` is taken by its position. A primary key that is not generated (such as a `uuid` without a default) is copied, and the server refuses the double. Typing into a generated column is still allowed, and the server refuses it. A row whose key is a `FLOAT` cannot be found by it on MariaDB, as before.
- Negative checks: 13 rules were removed one at a time, and a window test failed for each: clearing on sort or reload, the footer giving the keyboard back, the real end, the `NULL` note, `NOT NULL` in cut and set NULL, blank spreadsheet cells, the limit, the right-click inside a selection, new rows after the last one, scrolling on a drag, Delete against Restore, rows past the held pages, and the long Review list. For the fixes after the reviews, 34 more were removed one at a time, and a test failed for each.
- In the real app: recipe `select-many`, and `copy-cells` and `edit-rows` again. A drag past the bottom and right edges scrolls, and 50,000 rows copied to another X11 app.
- Screenshots: `docs/screens/f7-block-menu.png`, `f7-pasted-past-end.png`, `f17-rows-picked.png`, `f17-rows-deleted.png`.
- Not built, for a later round: filling a whole selection from one copied cell, selecting a whole column, `Ctrl Shift` with an arrow to jump to the edge, blocks picked apart, and "Copy as" CSV, JSON or SQL.

### F8: SQL editor focused database/schema and catalog filtering

- [x] Depends on: `F4a`, `P5`.
- [x] Bug: filtered databases still show in SQL editor autocomplete. `SchemaCatalog::load` (`core/src/sql/query/complete.rs`, called from `app/src/sql_editor/mod.rs`) calls `driver.schemas()` without applying `SqlConfig.shown_schemas`. Respect `shown_schemas` (and the tree's session "Show all" state).
- [x] Bug: table columns/fields are missing from autocomplete on large servers. `SchemaCatalog::load` caps column loading at `MAX_DESCRIBED_TABLES = 200` via sequential one-by-one `describe()` calls, so hidden databases and large databases (e.g., 636 tables where `tasklist` starts with `t`) leave tables with zero columns. Replace the 200-table sequential cap with bulk column loading per shown schema (`information_schema.columns` / `pg_attribute`) and/or lazy on-demand `describe` for tables referenced in the query.
- [x] Change: focused database / schema toolbar selectors (operator decision).
  - **MariaDB**: 1 dropdown listing shown databases (or all when "Show all" is active) that runs `USE <db>` on the query tab's `QuerySession`. Auto-select when the connection has a default `Database` or only 1 shown database, so unqualified queries (`SELECT * FROM tasklist;`) work without "No database selected".
  - **Postgres**: 2 dropdowns — **Database + Schema**. Switching Database lists `pg_database` and reopens the query tab's `QuerySession` on that database; switching Schema runs `SET search_path` inside that database.
- [x] Live: window tests on both Postgres and MariaDB covering `shown_schemas` filtering in completions, column completions on tables past #200, MariaDB database switching (`USE`), and Postgres database + schema switching.

#### F8 findings, 2026-12-15

- **Bulk catalog loading**: Added `SqlDriver::catalog_tables(&self, schemas: &[String])`, deleting `MAX_DESCRIBED_TABLES = 200` from `SchemaCatalog`. Postgres runs two bulk `ANY($1)` queries against `pg_class`/`pg_attribute`; MariaDB runs chunked `IN (...)` queries against `information_schema.tables`/`information_schema.columns`. `SchemaCatalog::load_filtered` applies `SqlConfig.shown_schemas` unless sidebar `"Show all"` is active.
- **MariaDB prepared `DATABASE()` pitfall**: Running `SELECT DATABASE()` through `conn.exec` (prepared statement cache) binds `DATABASE()` at `PREPARE` time, so later `EXECUTE` calls returned `NULL` even after `USE <db>`. `MariaDbDriver::current_database` uses text protocol (`conn.query_first`) instead.
- **Focused context toolbar selectors**: MariaDB shows `"sql-db-select"` (`USE <db>`), auto-selecting the configured default DB or sole shown DB; Postgres shows `"sql-db-select"` (`Connected::open_sql_driver_in_database`, keeping the prior session intact on failure) and `"sql-schema-select"` (`SET search_path TO ...`). Observing the sidebar `ObjectTree` refreshes visible DBs/schemas and completions live when `"Show all"` is clicked.
- **Negative checks**: (1) Ignoring `allowed` in `SchemaCatalog::load_filtered` failed `sql::query::complete::tests::catalog_load_filtered_excludes_hidden_schemas_and_prioritizes_preferred` (`8 passed; 1 failed`) and both `filtered_bulk_catalog_past_200_and_use_schema` tests (`0 passed; 2 failed`); (2) capping bulk columns at `table_index < 200` failed both `filtered_bulk_catalog_past_200_and_use_schema` tests (`0 passed; 2 failed`); (3) making `use_schema` a no-op failed both `filtered_bulk_catalog_past_200_and_use_schema` tests (`0 passed; 2 failed`). Restored after each check.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed; `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` passed 298/299 pre-merge and 302/303 after merging `origin/main` (`F5b` + `F6`) (`49` app lib, `67` app window, `139` core lib, `4` connections, `5` redis_live, `28` sql_conformance, `8` sql_query, `2` ssh_tunnel, `1/2` update where `reads_the_latest_release_of_a_public_repo` hit HTTP 403 on unauthenticated `api.github.com` in this VM). Windows release screenshots were not captured on this headless Linux VM.

### F9: SQL editor autocomplete and writing ergonomics

- [x] Depends on: `F8`.
- [x] Bug: `Tab` and `Enter` do nothing on the autocomplete popup (`app/tests/window/sql_editor.rs` tested `state.insert_completion(...)` directly and never pressed `Tab` or `Enter`). Fix both `Tab` and `Enter` to confirm the selected completion and add real key-press window tests.
- [x] Bug: click/accept completion text mismatch. `push_table_candidate` displays `db.table_name` in `label` but always inserts bare `table_name`. Operator rule: insert bare `table_name` when a focused DB/schema matches the table's DB/schema; insert full `db.table_name` when no DB is selected (or the table belongs to another DB/schema).
- [x] Change: context-aware SQL autocomplete (including statement start). Today `suggest()` at empty statement start (`before_tokens.is_empty()`) ranks unreferenced columns at priority 1 and keywords at priority 4, so `MAX_COMPLETIONS = 100` drops all keywords and shows random columns on line 1. Make completion clause-aware: suggest statement-starter keywords (`SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `CREATE`, `ALTER`, `DROP`, `SHOW`, `DESCRIBE`, `EXPLAIN`, …) first on an empty statement, and clause-appropriate keywords, columns, and tables in `SELECT`, `FROM`, `JOIN`, `WHERE`, `GROUP BY`, `ORDER BY`, etc. to help avoid syntax errors.
- [x] Change: editor shortcuts and helpers. Add toggle line comment (`Ctrl+/` / `Cmd+/`) and auto-uppercase SQL keywords (auto-closing quotes/brackets and `Tab` indentation already work per operator). Register new shortcuts in `app/src/settings/shortcuts.rs`.
- [x] Unit and live: tests covering statement-start keyword completions, `Tab` and `Enter` confirmation, bare vs. qualified table insertion, toggle comment, and keyword auto-uppercase.

#### F9 findings, 2026-12-15

- **`Tab` and `Enter`**: gpui-kit 0.13 already confirms the selected completion on `Enter`, and on Linux it did so both in a window test and in the real app under X11. It leaves `Tab` to indentation on purpose (its own test says "Tab is used for indentation and inline completion, so it is deliberately not treated as an alias"). `SqlEditor` now catches `IndentInline` (`Tab`) and primary `Enter` in the capture phase. While the menu is open, it routes a confirm to the menu through `EditorState::route_overlay_action` and stops the key. With the menu closed, both keys keep indenting and breaking lines. The Windows-only "Enter does nothing" could not be reproduced here. A likely cause is the insert mismatch below: accepting `db.table` inserted the bare `table` that was already typed, so nothing seemed to happen. The operator should recheck `Enter` on Windows.
- **Bare vs. qualified insert**: `SchemaCatalog` gained `focused_schema`. `load_filtered` sets it from `preferred`, and `prioritize_schema` became `focus_schema`, which also sets it, so the MariaDB `USE` and Postgres schema switches update it. A table inside the focused database or schema inserts as `table`. Any other table, or every table when no database is selected, inserts as `schema.table`. A typed `schema.` qualifier keeps the bare name. Names the dialect would not read back unquoted (Postgres upper case, spaces, hyphens) go through `Dialect::quote_ident`, and so do column inserts.
- **Clause-aware completion**: `suggest` classifies the tokens before the cursor into statement start, subquery `(`, MariaDB `USE`, table reference, after a table reference, `INSERT INTO t (` column list, expression start, or after an expression. The section (`SELECT`, `WHERE`/`ON`/`HAVING`, `GROUP BY`, `ORDER BY`, `SET`, `VALUES`, `WITH`, `LIMIT`) is found by scanning back at parenthesis depth 0, and an open subquery is classified on its own. Each context pushes its likeliest candidates first. Examples: statement starters only on an empty statement; `WHERE`/`JOIN`/… after `FROM t a`; the named tables' columns after `WHERE`/`BY`/`SET`; `AND`/`OR`/`IS`… after an expression; `BY` after `ORDER`; `JOIN` after `LEFT`. The sort now puts names that start with the typed text before names that only contain it, then sorts by priority. Keywords keep the order they were pushed in, because the sort is stable. That is what lets `SELECT * F` show `FROM` first on a 636-table catalog.
- **Toggle comment and upper case**: `core::sql::query::editing` has pure `toggle_line_comment`, which comments at the block's smallest indent, skips blank lines, leaves out a line the selection only reaches the start of, and removes `--` with one space. It also has `keyword_to_uppercase`. `split::code_at` decides that a word is outside strings, comments, quoted identifiers and dollar quotes. The editor binds `ctrl-/` (`cmd-/` on macOS) in `SqlEditor > Input`. It upper-cases a keyword when a single typed delimiter follows it, reading `InputEditsEvent`. Paste, completion accept and the rewrite itself are ignored because they are not one-delimiter insertions. The keyword list leaves out words that are also common identifiers (`key`, `count`, `name`, `user`, `date`, …), because MariaDB table names are case-sensitive on Linux.
- **Gotcha**: `EditorState::replace` runs the completion trigger, so an upper-case rewrite reopened the menu. `SqlCompletionProvider::with_mute` takes a shared flag that `SqlEditor::rewrite` sets around its own edits.
- **Gotcha**: with the menu open, `Enter` accepts rather than breaking the line, even when the typed word already equals the suggestion. This matches common editors; press `Escape` first to get a newline.
- **Deviation**: the F8 test `postgres_editor_switches_database_and_schema_and_filters_schemas` asked for completions at the end of `SELECT o.f8_ FROM orders_pg o`. That caret sits on the alias, where only keywords now appear. `completion_labels` now takes a `|` caret marker, and the test puts the caret after `o.f8_`, as its comment intends.
- **Negative checks** (restored after each):
  1. Returning `Unknown` for an empty statement failed `statement_start_offers_statement_keywords_not_columns`.
  2. Ignoring the focus rule failed `table_inserts_bare_in_focused_schema_and_qualified_elsewhere` and `mariadb_table_completion_inserts_bare_name_only_in_the_focused_database`.
  3. Restoring priority-first sorting failed `table_inserts_bare_in_focused_schema_and_qualified_elsewhere`.
  4. Removing the `Tab` capture failed `postgres_tab_and_enter_accept_completions_from_the_keyboard`, which typed `c_bigi  `.
  5. Removing the edits subscription failed `postgres_editor_offers_statement_keywords_uppercases_keywords_and_toggles_comments`, which kept lower case.
  6. Removing the toggle action failed the same test.
- **Real app (Linux, X11 via Xvfb with software Vulkan, throwaway Secret Service keyring, `KRUST_CONFIG_DIR` in a temp folder)**:
  - The statement-start menu (`docs/screens/f9-statement-start.png`).
  - Typing lower case, then `Enter` and `Tab` (`docs/screens/f9-typing-enter-tab.png`).
  - `Ctrl+/` on a three-line selection (`docs/screens/f9-toggle-comment.png`).
  - Windows was not run.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran against Postgres, MariaDB and Redis in Docker: `49` app lib, `67/70` app window, `149` core lib, `4` connections, `4/5` redis_live, `28` sql_conformance, `8` sql_query, `0/2` ssh_tunnel, `1/2` update. Every failure is environmental. Docker Hub answered `429 Too Many Requests` for the bastion image, so the five SSH tests could not reach `127.0.0.1:12222`. GitHub answered `403` to the unauthenticated update check. `connections_ui::verify_checks_the_certificate_and_takes_a_ca_file` showed `the server's certificate failed the check: BadSignature` instead of "not signed by a trusted authority": this container's trust store differs, and F9 changes no TLS code. CI reruns all of these on Linux and Windows.
- **Still open**: ~~there is no setting to turn off keyword upper-casing~~ (closed by the F9 follow-ups below). Recheck `Enter` and `Tab` on the Windows build.

#### F9 follow-ups findings, 2026-12-16

Built on the `f9-follow-ups` branch from `main` at `eec06fc`, on a headless Linux VM with Postgres 17.12 and MariaDB 11.8.10 in Docker.

- **Completion after an alias**:
  - **Root cause**: in `classify` (`core/src/sql/query/complete.rs`), `AS` was in the same "only a keyword can follow" group as `IS` and `LEFT`. So while an alias was typed after `AS`, the menu offered every keyword that matched, for example `CREATE` and `DATABASE` for `AS at`. A quoted alias (`AS "at`) even offered columns.
  - **Fix**: a new `classify_as` looks at what comes before `AS`. After a select-list expression (including `RETURNING`) or after a `FROM`, `JOIN`, `UPDATE` or `INTO` table reference, it returns `Clause::Alias`, which suggests nothing. Elsewhere (`WITH x AS`, `CAST(x AS`, `CREATE VIEW … AS`) keywords stay. Once a space follows the alias, the usual lists come back.
- **Setting to turn off keyword upper-casing**:
  - **Where**: an "Uppercase SQL keywords as you type" switch (`settings-uppercase-keywords`) in Settings > General, on by default.
  - **Saved in** `<config_dir>/preferences.json` by the new `krust_core::preferences::Preferences { uppercase_keywords }`. It has serde defaults, so later fields load from an older file. A missing or corrupt file gives the defaults.
  - **One source of truth**: `AppState.preferences` (an `Entity<Preferences>`). The editor reads it when it would rewrite a keyword, and a failed save shows a red line under the switch.
  - **One atomic write**: connections, query history and preferences now share `core/src/atomic_write.rs`. The `.tmp` names are the same as before.
- **Tests**:
  - Unit test `an_alias_after_as_gets_no_suggestions_until_it_is_finished`.
  - Four `preferences::tests`: missing file, save and load back, corrupt file, and an empty object with unknown fields.
  - Live window test `sql_editor::postgres_keyword_uppercasing_turns_off_in_settings_and_stays_off`. It types `select `, turns the switch off, types again and checks the text stays lower case, then reads `false` from a fresh `AppState` on the same folder.
- **Negative checks**, each restored afterwards:
  1. `AS` back in the keyword group: the alias test failed on `SELECT email AS `.
  2. The default set to `false`, `load` ignoring the file, or `load` panicking on bad JSON: the matching preferences tests failed.
  3. The editor ignoring the flag: the window test failed at the lower-case check.
  4. Settings not saving, or `AppState` not loading: the window test failed at the fresh-load check.
- **Real app** (Xvfb, `KRUST_CONFIG_DIR` in a temp folder):
  - `docs/screens/f9b-settings-uppercase.png`: the switch in Settings > General.
  - `docs/screens/f9b-lowercase-alias.png`: after the switch was turned off (the file then read `"uppercase_keywords": false`), `select email as e` stayed lower case, and no menu opened while the alias was typed.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 344 tests and 342 passed: `49` app lib, `76/77` app window, `161` core lib, `4` connections, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `2` ssh_tunnel and `1/2` update. The 2 failures are environmental: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store. The SSH tests ran against a stand-in bastion built from the local `postgres:17` image, because Docker Hub answered 429 for `alpine:3.22`.
- **Open**:
  - A derived-table or function alias (`FROM (SELECT …) AS x`, `FROM f() AS g`) still offers keywords, as before.
  - A quoted alias (`AS "x`) still gets suggestions, because the tokens can't show that the quote is still open.
  - With no config folder at all, the switch lasts only until the app closes.

### F10: auto-reconnect on dropped SQL connections

- [x] Depends on: `P5`.
- [x] Bug: dropped TCP connections (`os error 10054` / `Connection to the server is closed.`) leave `SqlEditor` (and table browser) holding a dead `Conn`/`Client` socket with no recovery except manually disconnecting the whole connection (which triggers `close_tabs_of` in `app/src/shell/mod.rs` and loses open tabs and unsaved SQL).
- [x] Change (operator decision): auto-reconnect transparently when a query or read hits a closed connection (reopen the dead `QuerySession` / `SqlDriver` and retry where safe, showing a clear notice if session state or an open transaction was reset, plus a manual Reconnect button if auto-reconnect fails), keeping all open tabs intact.
- [x] Live: window tests simulating a server-killed or dropped connection on MariaDB and Postgres and verifying automatic recovery without closing open tabs.

#### F10 findings, 2026-12-15

Built on the `claude/f10-auto-reconnect` branch from `main`, on a headless Linux VM with Postgres 17.12 and MariaDB 11.8.10 in Docker.

- **Design**: `core/src/sql/reconnect.rs` adds `ReconnectingDriver`, a `SqlDriver` that wraps one session and swaps in a new one when the connection is gone. `connections::connect` wraps the shared session (tree and table tabs), and `Connected::open_sql_driver` wraps each editor tab's `QuerySession`. The connector reopens with the same `SqlConfig`, password and SSH tunnel address. The password stays in memory for the session's life, never on disk. Tabs never see the swap, so nothing closes.
- **What runs again, and what does not**:
  - Catalog and grid reads (`schemas`, `tables`, `describe`, `browse`, `count`, `estimate`, `databases`, `current_database`, `catalog_tables`, `use_schema`) that fail with `SqlError::Connection` run once more on the new session.
  - Before user SQL (`execute`) and saved edits (`apply`), the session is pinged, and a dead one is replaced first. So the usual case, a connection that dropped while idle, never sends the statement to a dead socket and never shows an error.
  - A call cut off mid-run is not run again, because it may have taken effect. The error says "krust reconnected, but the statement may not have run: check, then run it again", or for edits "the changes may not have been saved: refresh to check". The one exception is a single read-only statement (`SELECT`, `SHOW`, `DESCRIBE`, `VALUES`, `TABLE`, `EXPLAIN` without `ANALYZE`, and no `INTO` or `FOR UPDATE`), which runs again.
  - A `SqlError::Connection` on a session that still answers a ping is returned as is. MariaDB maps some non-transport driver errors to `Connection`, and those must not trigger a reconnect.
- **State**: the schema or database chosen with `use_schema` (the F8 toolbar) is chosen again on the new session. `SET` values, temporary tables and an open transaction are lost. The editor's status then reads "Reconnected: session settings, temporary tables and any open transaction were reset" (warning color) until the next run. `SqlEditor::notice_reconnects` compares `QuerySession::reconnects()` on each render, so a reconnect during a catalog load or a switch shows too.
- **Manual Reconnect**: when reconnecting fails, the statement's error ends with "Reconnecting failed: … Use Reconnect to try again". The status shows "Connection lost" and a Reconnect button (`sql-reconnect`) appears. The status then moves to "Reconnecting…", and on to the notice or "Reconnect failed: …".
- **Ping**: `SqlDriver::ping` defaults to `Ok`. Postgres checks `Client::is_closed()` and then runs `simple_query("")`. MariaDB uses `COM_PING`. Both time out after `PING_TIMEOUT` (5 s), counted once the session lock is held, so a long call on the same session does not count against it.
- **Gotcha, Postgres**: `pg_terminate_backend` on a statement that is running returns a server error `57P01` ("terminating connection due to administrator command"), not a transport error. `PgDriver`'s `sql_error` now maps the codes with which the server ends a session (`57P01`, `57P02`, `57P03`, `57P04`, `57P05` idle session timeout, `25P03` idle in transaction timeout) to `SqlError::Connection`. MariaDB's `KILL CONNECTION` already arrived as a connection error.
- **Tests**:
  - Seven unit tests in `reconnect.rs` with fake sessions cover:
    - a read retried on the new session in the same schema;
    - an idle drop before a write and before `apply`;
    - a write cut off mid-call not run again;
    - a read-only statement run again;
    - a live session's connection error passed through;
    - a failed reconnect, then a manual recovery;
    - the read-only classifier.
  - `core/tests/sql_reconnect.rs` (8 live tests) opens sessions as the app does and kills them on both stores, with `pg_terminate_backend` or `KILL CONNECTION`. It covers a write after an idle drop, a shared-session read, `use_schema` restored, and a statement cut off mid-run.
  - `app/tests/window/reconnect.rs` (3 live window tests) covers:
    - an editor tab whose session is killed on Postgres and on MariaDB, which runs on a new session with the notice, the same tab and its SQL;
    - a Postgres scratch login role made `NOLOGIN` while its sessions are killed, so that auto-reconnect fails, the Reconnect button appears, fails once, and then succeeds after `LOGIN`. The role is dropped at the end.
- **Negative checks** (restored after each):
  1. No ping before writes: 2 live tests and the idle-drop unit test failed.
  2. The shared session not wrapped: both `the_shared_session_reads_again_after_a_drop` tests failed.
  3. The schema not restored: both `use_schema` live tests and the read unit test failed.
  4. No retry of read-only statements: `a_read_only_statement_cut_off_mid_call_runs_again` failed.
  5. Without the `57P0x` mapping, the Postgres mid-run test failed with `Server { code: "57P01" }` (seen on the first run).
  6. No `notice_reconnects` and no Reconnect button: all 3 window tests failed.
  7. Reconnecting turned off in core: all 3 window tests failed.
- **Real app** (Xvfb, `KRUST_CONFIG_DIR` in a temp folder, sessions killed with `psql` in the container):
  - `docs/screens/f10-reconnected.png`: the editor ran on backend 4271 after 4241 was killed, with the notice, and the `type_matrix` tab still open.
  - `docs/screens/f10-cut-off-statement.png`: a `DO … pg_sleep(10)` killed mid-run, reported and not run again.
  - `docs/screens/f10-table-tab-after-drop.png`: Refresh on the table tab after its shared session was killed, read through a new backend, 4346.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 322 tests and 315 passed: `49` app lib, `67/70` app window, `146` core lib, `4` connections, `4/5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `0/2` ssh_tunnel and `1/2` update. All 7 failures are environmental and the same as on the F9 branch. Docker Hub answered 429 for the bastion image, so the 5 SSH tests had no bastion. `api.github.com` answered 403. The TLS verify window test failed on this container's trust store.
- **Open**:
  - ~~A dropped SSH tunnel is not reopened.~~ Closed by the SSH tunnel reopen findings below.
  - Table tabs show no notice: their reads hold no session state, and `apply` is one transaction.
  - The editor's error panel places a connection error at line 1, column 1, as it did before.
  - Windows (`os error 10054`) was not run here. The same code path handles it, since it maps to `SqlError::Connection`.

#### SSH tunnel reopen findings, 2026-12-16

Built on the `ssh-tunnel-reopen` branch from `main` at `eec06fc`, on a headless Linux VM with Postgres 17.12 in Docker and the dev SSH bastion.

- **What failed**: when the bastion ended the SSH session, the russh session task stopped. The tunnel's accept loop kept the local port open, but every `channel_open_direct_tcpip` on the shared handle failed with `SendError`. F10 then reconnected Postgres through the same port and failed with "Connection reset by peer (os error 104). Use Reconnect to try again".
- **Fix** (`core/src/ssh/tunnel.rs` only, no API change):
  - Connecting, the host key check and authentication moved into `open_session`.
  - The accept loop forwards through a `Forwarder` that holds the SSH settings, the secret, `known_hosts`, the target, and the session in a `tokio::sync::Mutex<Arc<Handle>>`.
  - When opening a channel fails because the session is gone (`SendError` or `Disconnect`), it opens a new session and tries once more. A channel the server refuses (it cannot reach the target) does not trigger this.
  - Connections that find the session dead at the same time share one new session. `reopen` reconnects under the lock, and only if the slot still holds the dead handle (`Arc::ptr_eq`).
  - The new session checks the host key again, so a changed key fails. A failed reopen leaves the dead handle in place, and the next connection tries again.
  - The local port stays the same, so F10's reconnect, the tree, editor tabs and Redis recover with no change of their own.
- **Dev bastion**: OpenSSH 10's `PerSourcePenalties` refused this client for about a minute after the tests' unauthenticated host-key probes, so a test file run straight after another failed with "Disconnected". `dev/bastion/Dockerfile` now sets `PerSourcePenalties no`. With penalties on, the third back-to-back run of `ssh_tunnel` + `ssh_reopen` failed; with them off, three back-to-back runs passed.
- **Tests**:
  - Unit test `a_dropped_session_is_opened_again_once_with_its_host_key_checked`, against an in-process russh server. After a drop, 4 concurrent connections echo through the local port and the server receives exactly 2 passwords (the first login and one reopen). With a changed key in `known_hosts`, the reopen fails before any password is sent. With the key restored, the next connection works.
  - Live test `core/tests/ssh_reopen.rs`, in its own binary because it ends every `krust` SSH session on the bastion. It connects through `connect()` and `open_sql_driver` to `pg_private`, then kills the SSH sessions with `pkill -f 'sshd(-session)?: krust'` in the bastion container. Then the shared session's `tables()`, an editor tab's query (`reconnects() == 1`) and a new editor tab all run at once and succeed, sharing one new SSH login.
- **Negative checks**, each restored afterwards:
  1. No reopen: the unit test failed at the first echo after the drop, and the live test failed with os error 104.
  2. Reconnecting outside the lock: the server received 5 passwords instead of 2.
  3. A changed key accepted: the unit test failed ("the connection was forwarded").
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 340 tests and 338 passed: `49` app lib, `75/76` app window (its SSH tests included), `157` core lib, `4` connections, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. The 2 failures are environmental: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store. The SSH tests ran in CI order, back to back, against a stand-in bastion built from the local `postgres:17` image with the same `sshd_config`, because Docker Hub answered 429 for `alpine:3.22`.
- **Open**:
  - When a reopen fails (changed host key, wrong password), the user sees Postgres's "Connection reset by peer", not the SSH error.
  - A silent network drop (no FIN or RST) recovers only once keepalive ends the session, about 90 s. Not tested.
  - MariaDB and Redis through a reopened tunnel were not live-tested. The fix works below the database protocol.
  - The `Arc::ptr_eq` check is not pinned by a test: on the single-threaded test runtime, later callers wait on the lock and get the new session.
  - The SSH password or key passphrase stays in memory while the tunnel lives, the same rule F10 uses for the database password.

### P12: workspace persistence

- [x] Depends on: nothing. Built on top of the F9 follow-ups branch, because both change the SQL editor.
- [x] Change: preserve open tabs (table tabs, SQL editor tabs including unsaved SQL drafts, Redis tabs) across disconnect/reconnect and app restarts, separate from `F10`'s connection recovery.

#### P12 findings, 2026-12-16

Built on the `p12-workspace` branch (stacked on `f9-follow-ups` until that merged), on a headless Linux VM with Postgres 17.12, MariaDB 11.8.10 and Redis in Docker.

- **Behavior**:
  - Each connection's tabs come back when it opens again, after a disconnect or a restart. They keep their order, the active tab, the SQL in editor tabs (never-run drafts included) and the `Query N` numbers.
  - Closing a tab yourself (the close button, the `F4b` menu items, a deleted key) removes it from the saved list. A disconnect or closing the window does not.
  - Tabs are restored only when the connection has no tabs open. Pending row edits and grid results are not saved: tables reload, and the discard prompt still guards pending edits before a tab closes.
- **Data shape** (`core/src/workspace.rs`):
  - `Workspace { tabs: Vec<SavedTab>, active: Option<usize> }`, where `SavedTab` is `Table { schema, name }`, `Query { number, sql }`, `RedisKey { database, key }` or `RedisConsole`.
  - One file per connection, `<config_dir>/workspace/<connection_id>.json`, with `"version": 1`, written with the shared atomic write.
  - A Redis key is a JSON string when it is UTF-8 and a byte array otherwise.
  - A missing, corrupt or other-version file restores nothing, and an active index past the end is dropped.
  - Only names, SQL text and key bytes are stored, never secrets.
- **Saving** (`app/src/shell/workspace.rs`):
  - `workspace_of` is the one place that builds a connection's workspace from its open tabs, and `save_workspace` the one place that writes it.
  - Opening and closing a tab save at once. SQL edits save 1 s after typing pauses, through a new `SqlEditorEvent::SqlChanged`, which also fires when a history entry is loaded. Closing the window saves every connection.
  - A disconnect does not wipe the list because `close_tabs_of` saves the open tabs before it closes them.
  - When the connection no longer exists, `save_workspace` deletes its file instead, which covers Delete and any save still waiting.
- **Bug found while building**: right after a restore, `Ctrl+N` did nothing. Each restored editor took the focus as it opened, so the keyboard could end up in a hidden one. The restore now gives the focus to the active tab.
- **Tests**:
  - 5 core unit tests: round trip, non-UTF-8 key, missing or corrupt file, active index past the end, and delete.
  - 6 window tests in `app/tests/window/workspace.rs`:
    1. Reconnect, live: a table tab and a query tab with SQL typed but not run, then disconnect and connect.
    2. Restart: relying once on the 1 s save and once on the window close, with `Query 2` numbering after the restore.
    3. A closed tab stays closed, through the close button and "Close tabs to the right".
    4. A Redis non-UTF-8 key tab and the Console, with the key tab active.
    5. Deleting a connection deletes its file.
    6. A saved table that was dropped opens on its normal error.
- **Negative checks**, each restored afterwards:
  - **Reconnect test** failed with:
    - no restore;
    - the disconnect not saving first;
    - the disconnect saving after closing, which wiped the list;
    - the active tab not restored;
    - the focus fix removed.
  - **Restart test** failed with no 1 s save, with no save on window close, and with restored numbers not counted.
  - **Closed-tab test** failed with no save on tab close.
  - **Redis test** failed with no restore, and with the key saved as its display text.
  - **Delete test** failed with the file left in place.
  - **Core tests**: each failed under its matching fault.
  - **Dropped-table test**: no negative check, because it covers behavior that already existed.
- **Real app** (Xvfb, `KRUST_CONFIG_DIR` in a temp folder):
  - `docs/screens/p12-before-crash.png`: a `type_matrix` tab and `Query 1` with SQL that was typed but not run. The workspace file already held both tabs, the SQL and `"active": 1`.
  - `docs/screens/p12-after-restart.png`: krust was then ended with `kill -9`, started again and connected. The same tabs, the unrun SQL and the active `Query 1` came back.
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 358 tests and 356 passed after `main` was merged in and the reconnect race fixed: `49` app lib, `83/84` app window (the 6 `workspace::` tests included), `167` core lib, `4` connections, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. The 2 failures are environmental: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store.
- **Reconnect race fixed in the CI run** (an F10 bug already on `main`, not caused by P12):
  - Symptom: `reconnect::postgres_reconnect_button_appears_when_reconnecting_fails` failed on Linux CI with "Reconnected: …" where "Ready" was expected. Locally it failed 8 of 20 runs, on this branch and on `main` alike.
  - Cause: a manual Reconnect raises the driver's reconnect count on the tokio thread before its GPUI task reports. A render in between ran `notice_reconnects`, which replaced "Reconnecting…" with the "Reconnected" notice and enabled Run. A run then started, and the late report set the notice again over the run's "Ready".
  - Fix: `notice_reconnects` leaves the status alone while it reads "Reconnecting…"; the manual Reconnect's own report sets it.
  - New test `reconnect::postgres_manual_reconnect_keeps_reconnecting_until_it_reports` waits until the count is raised but the report has not come, and checks the status still reads "Reconnecting…" and Run is disabled. It failed 3 of 3 runs without the fix and passed with it. The flaky test then failed 0 of 20 runs.
  - The reconnect tests now give each scratch login role its own name, because two of them running at once ended each other's sessions.
- **Open**:
  - After a crash, up to 1 s of typing is lost, and so is a tab switch made since the last save.
  - A restored Redis key tab keeps its saved database even when the key tree shows another. Switching the tree's database closes it, as it does for other key tabs.
  - Query history files are not deleted with their connection, as before.

## 0.3.0 feedback

The operator's feedback after `v0.3.0`, on a MariaDB table with foreign keys (`spi_lembarkonfirmasi`). Each item branches from `main` and targets `main`, with ticked boxes, a findings block, and screenshots under `docs/screens/<pr>-*.png`.

### F11: foreign key peek and picker

- [x] Depends on: `F5` (foreign key metadata, `ForeignKey` in `core/src/sql/mod.rs`) and `P6` (row editing).
- [x] Change: peek. A foreign key cell (for example `WorkpaperID = 2`) gets a small magnifier button. It opens a small table view of the referenced table, with the referenced row first and a few more rows below it. It reads only a small first page (keyset, like the grid) and loads more on scroll or search. Like Prisma Studio or Drizzle Studio.
- [x] Change: picker. When editing a foreign key cell, the same small view opens as a picker: search, select a row, and its key becomes the cell's value as a pending edit (keyed by primary key, reviewed in Review & apply). This replaces "open the other table, copy the value, paste it".
- [x] Open for the design: composite foreign keys, a NULL choice for nullable keys, which columns the small view shows on wide tables, and read-only connections (peek only).
- [x] Related open item from `F5`: clicking an `FK` tag does not jump to the referenced table yet; the design may fold that in.
- [x] Design: approved by the operator, 2026-12-22. Canvas row "Grid: foreign key peek and picker", y=18200, frames `Foreign key / 1` and `/ 2`.
  - Peek: a magnifier in the selected or hovered foreign key cell opens a popover under it with the referenced row first, the rows after it, a search box and "Open table".
  - Picker: editing the cell opens the same popover; typing in the cell searches, Enter takes the highlighted row, and "Set NULL" shows on nullable columns only.
  - The popover shows the key and the first columns that fit, with a column menu for the rest. A composite key fills all its cells from the picked row. A read-only connection gets the peek only.

#### F11 findings, 2026-12-25

- `core/src/sql/browse/referenced.rs` (`ReferencedRows`) plans the reads: from the referenced key on, one exact key, or a search over the key and the text columns, 50 rows at a time. `Seek` got `inclusive`, and may name only the first sort columns, which a composite key needs.
- `app/src/table_browser/reference.rs` is the popover, in a mode `Peek` or `Pick`. A newer read takes the place of the one in flight, so an older answer never shows.
- Peek opens from the magnifier or with `Alt+Enter`. On a read-only table, and on a row marked for delete, editing opens the peek.
- A typed key is never swapped. In a number column `2073` highlights only the row with exactly that key, and words such as `rat` are never staged. In a text key column the exact key wins, else the first match.
- A composite key fills all its cells in one undo step, and `Set NULL` shows only when every column of the key is nullable.
- Negative checks: each rule above has a test that failed with its code removed (24 window tests on both stores, 13 unit tests, one conformance check per store).
- Deviations: the magnifier is on the left in number columns, which krust aligns right. `Current value` stands after the last column, not in place of it. "Open table" opens the tab without a filter, as no way to do that exists.
- Limits: a column in several foreign keys uses the first by constraint name. A key with a binary column keeps the plain editor. A search with few matches reads the whole table (0.3 to 0.4 s on `big_table`), and one that was replaced still finishes on the server.
- Open: copying from the popover, and Page Up and Page Down in it. Clicking an `FK` tag in the header still does nothing. Not checked on Windows or macOS.
- Screenshots: `docs/screens/foreign-key-*.png`. Recipe: `krustctl recipe foreign-keys`.

### F12: filter bar: column search, mixed AND/OR, layout

- [x] Depends on: nothing. The filter model already nests (`Filter::And` / `Filter::Or` in `core`, with dialect tests for an `Or` inside an `And`), so mixing needs no new SQL compiler, only the builder in `app/src/table_browser/` (`filters.rs`, `mod.rs`).
- [x] Bug: a text column should start on "contains" (`LIKE '%…%'`). `OpKind::for_kind` already lists `Contains` first for text, but a new condition starts on the first column (often an integer `ID`, so `=`), and `set_draft_column` keeps `=` when the column changes because `=` also suits text. Change: when the column changes and the operator was the old column's default, switch to the new column's default.
- [x] Change: the column list in each condition gets a search box, for tables with hundreds of columns (the operator's MariaDB has a 636-table database and wide tables).
  - Built with gpui-kit's searchable `Select` instead of `Combobox`; see "F12b findings" for why.
  - Route (found 2026-12-16): gpui-kit 0.13 has a searchable `Combobox` (`gpui-component` `combobox.rs`: `ComboboxState::new(SearchableVec, …).searchable(true)`, `Combobox::new(&state).search_placeholder(…)`, `ComboboxEvent` on pick). Replace the `filter-column` `Button` + `PopupMenu` in `TableBrowser`'s filter panel with one `ComboboxState` per draft, call `set_draft_column` from its pick event, and move the `filter_from_menus` / `bad_filter_value` window tests from `popup-menu` clicks to typing in the search box.
- [x] Change: mix AND and OR, for example `ID = 1 AND Name = 'A' OR Name IS NOT NULL`. Today "Match all" / "Match any" applies one connector to every condition. Design choice to make: a per-row `and` / `or` switch with SQL precedence (AND before OR), or explicit groups. Either way the bar shows the grouping it will run, so nobody guesses the precedence.
- [x] Change: layout. Conditions take one row each and push the grid down. Lay them out horizontally first, as compact chips that wrap to a new line only when the row is full.
- [x] Design: the small part (text default and column search) needs no design and can ship first. The AND/OR model and the horizontal layout need a canvas frame and the operator's approval.
  - Design approved by the operator, 2026-12-22: option `A`. Canvas row "Filter bar: mixed AND / OR, chips on one line", y=19500.
  - `A1` to `A3` (chosen): chips on one line that wrap, `AND` / `OR` between them switch on click, and an outline shows what `AND` binds. A chip opens a small editor. For `(a OR b) AND c`, "Group with next" in the chip's right-click menu (`A3`, with the result drawn under it) puts the chip and the one after it in their own outline.
  - `B` (not chosen): one line per `OR` group. The grouping is plain, but each group costs a line of grid height and `(a OR b) AND c` cannot be written.

#### F12 findings, AND / OR and chips, 2026-12-25

- `app/src/table_browser/filters.rs` holds the model: a first term and a list of (joiner, term), where a term is a condition or one group of conditions. `Chain::runs` splits at `OR`; the bar draws its runs and the filter compiles them, so the outline is what runs. All edits are pure functions there. `app/src/table_browser/filter_bar.rs` is the view.
- Every change queries at once. Filters are not saved in the workspace.
- Additions to the design: "Ungroup" in a grouped chip's menu, since a group could not be undone otherwise. "Enter" in the value field is also a button. `IS NULL` and `IS NOT NULL` apply when picked. A new condition takes the joiner of the last two terms. A duplicate joins with `AND`, so the rows stay the same until it changes.
- Limit: groups do not nest, so for `(a OR b OR c)` group from the right.
- The operators are named `IN`, `IS NULL` and `IS NOT NULL` now.
- Negative checks: compiling without `AND` first, or without groups, fails unit tests and window tests that compare the rows with a hand-written `WHERE` on both stores. Nine more rules of the bar each have a failing test.
- `cx.notify()` during prepaint or paint asks for no new frame, which window tests do not show because they draw on demand. It hid the first version of the popover, and it was why the status line could read "Rows 0–0 of 12" after a table opened (2 of 6 openings; none of 30 with the fix, `Grid::visible_rows_changed`).
- Open: the column search lists matches in table order, so `d` highlights `id` before a column named `d`. Not checked on Windows or macOS.
- Screenshots: `docs/screens/filter-bar-*.png`. Recipe: `krustctl recipe filter-bar`.

#### F12a findings, text default, 2026-12-16

- Operator's rule: number, date and other non-text columns start on `=`, text columns on "contains" (`LIKE '%…%'`, with `%` and `_` escaped as before).
- Change: `filters::op_for_new_column(op, from, to)` in `app/src/table_browser/filters.rs`, used by `set_draft_column`. The old column's usual operator gives way to the new column's. An operator the user picked stays while the new column takes it (`=` on one text column stays `=` on the next), and one the new column lacks becomes its usual one, as before.
- Tests: a unit test for the rule, and the Postgres and MariaDB window tests `a_filter_built_from_menus_…` now check that the builder starts on `=` for `id` and shows "contains" after `c_text` is picked, without opening the operator menu.
- Negative check: with the old rule (keep the operator when the new column takes it), both window tests failed with `Some("=")` against `Some("contains")`. Restored afterwards.
- Verification: `cargo fmt --all --check` and clippy passed. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 359 tests and 357 passed; the 2 failures are the environmental ones from the `P12` findings (`api.github.com` answered 403, and the TLS verify test on this container's trust store).
- Open: the column search box, mixed AND/OR, and the horizontal layout (the rest of `F12`).

#### F12b findings, column search, 2026-12-16

Built on the `f12-column-search` branch, stacked on `F12a` (PR #40), on a headless Linux VM with Postgres 17.12 and MariaDB 11.8.10 in Docker.

- **Change**: each condition's column list is a gpui-kit `Select` with a search box ("Search columns"). It replaces the `filter-column` `Button` and `PopupMenu` in `app/src/table_browser/mod.rs`.
  - Each `Draft` holds a `SelectState<SearchableVec<ColumnOption>>`. A `ColumnOption` is a data column index and its name, and its value is the index.
  - A pick (`SelectEvent::Confirm`) calls `set_draft_column`, so `op_for_new_column` still starts a text column on "contains".
  - The draft's `column` stays the one source of truth. The pick finds its draft by the select entity, so removing an earlier condition does not shift it.
- **Search**: typing keeps the columns whose name contains the text, ignoring case (gpui-kit's default match). The first match is highlighted, so Enter picks it.
- **Why `Select`, not the `Combobox` the route named**: both use the same searchable list. In the 0.13 source, `Combobox` lacks what the filter bar needs:
  - No `.id(…)`: its id is fixed to `("multi-combo-box", entity)`.
  - No test support, and no accessibility label or value.
  - In single mode it keeps the search text after a pick, so the next open shows the last filtered list.

  `Select` takes `.id(("filter-column", i))`. Its root is a test-supported combo box node, labeled "Column", whose value is the column name. It also clears the search on every close.
- **Size**: the trigger is 200 px wide and `small`, the same height as the value input beside it. The list is 280 px wide so longer names fit, and 360 px tall like the old menu.
- **Gotcha**: while the list is open, the trigger shows the highlighted row, not the picked one, because gpui-kit's `Select` draws its cursor. Typing `time` shows `c_time` before any pick. The condition's column changes only on a pick. Per the gpui-kit source (`clear_query_and_restore_cursor`), Escape and a click outside put the trigger back; this was not checked in the app.
- **Tests**:
  - `filter_from_menus` and `bad_filter_value` now type in the search box and press Enter. They read the column from the select's value instead of a button label.
  - New: `typing_in_the_column_list_narrows_it_and_a_click_picks_the_column`, on Postgres and MariaDB. It types `TEXT` and checks that the list shows exactly the columns with `text` in the name (`c_text` and `c_text_array` on Postgres, `c_text` on MariaDB). It then clicks `c_text`, checks the column and "contains", and checks that the next open shows the other columns again.
  - Each list row has the test id `("filter-column-option", index)` and its name as label.
- **Negative check**:
  - With `.searchable(false)`, the new test failed on both stores: the list kept all 17 rows in view instead of the matches.
  - On the old `Button` + `PopupMenu` code, it failed at its first check, with no column rows to find.
  - Restored afterwards.
- **Real app** (Xvfb, `KRUST_CONFIG_DIR` in a temp folder, dev MariaDB):
  - `docs/screens/f12b-column-search.png`: the list narrowed to `c_time`, `c_datetime` and `c_timestamp` for `time`.
  - `docs/screens/f12b-picked-text-column.png`: `c_text` picked from a `TEXT` search, on "contains".
- **Verification**: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed. `KRUST_LIVE=1 cargo test -p app --test window table_browser::` passed 16 of 16. `KRUST_LIVE=1 cargo test --workspace -j 2 --no-fail-fast` ran 361 tests and 359 passed: `50` app lib, `85/86` app window, `167` core lib, `4` connections, `5` redis_live, `28` sql_conformance, `8` sql_query, `8` sql_reconnect, `1` ssh_reopen, `2` ssh_tunnel and `1/2` update. The 2 failures are the environmental ones from the `P12` findings: `api.github.com` answered 403, and the TLS verify window test fails on this container's trust store.
- **Open**:
  - Mixed AND/OR and the horizontal layout (the rest of `F12`) wait for the operator's design approval.
  - The search matches a substring of the name only: no fuzzy match, and no search by type.
  - Windows was not run.

## 0.4.0 feedback

The operator's feedback on `v0.4.0`, collected 2026-12-17 on a MariaDB server with a 636-table database (`lenodb_dev_audit_improvement`). The UI rules it produced are in `AGENTS.md`.

### F13: database terms and searchable pickers in the Structure tab

#### Feedback (operator, 2026-12-17, on `v0.4.0`)

1. The Structure tab translates database terms into made-up words: "Next number" for `AUTO_INCREMENT`, "none", "Can be empty", "Block the delete", "Points to other tables". krust is for developers: show the real terms.
2. Default (and Type) should be a dropdown that still takes free text, offering common values such as `AUTO_INCREMENT` and `NULL`.
3. The Add foreign key card's column pickers have no search. Any list that can be long needs search.
4. The card's table search shows tables from databases the connection's database filter hides (`lenodb_dev_lpms.table_testing` while only `lenodb_dev_audit_improvement` is shown).
5. Question: can a foreign key point to another database? If not, why offer it?
6. Make these rules for every agent, not only one session (done: "UI rules" in `AGENTS.md`, read by Claude through `CLAUDE.md` and by Gemini CLI through `GEMINI.md`).
7. The Add foreign key card's table search spills an inline list into the card: use a dropdown.
8. Type (and Default) have no dropdown of common values. Anything with more than 5 options is a searchable dropdown by default; plain dropdowns only for 5 or fewer. Design from the human pain point, not "it works". There are likely more places like this.
9. "Easy to understand" means the UI. Technical content stays technical: the user is a developer. Picker options carry a one-line technical description (`ON DELETE CASCADE`: "Deletes the child rows").

#### Answers

- (5) MariaDB/MySQL: yes, InnoDB accepts `REFERENCES other_db.table(col)` on the same server, so offering shown databases there is right. Postgres: no, only another schema of the same database; the card already lists only that database's schemas there. The bug is (4), not cross-database keys as such.

#### What the code does today (read 2026-12-17)

- All wording is in `app/src/table_browser/structure/words.rs`: `default_text` returns "Next number" / "none" / "NULL", and `rule_text` turns each `ReferentialAction` into a phrase by direction (`Whose::Ours` / `Theirs`). `ReferentialAction::sql()` (core) already returns `CASCADE`, `RESTRICT`, ….
- `AddKey::new` (`add_key.rs`) reads every schema's tables itself, one `driver.tables(schema)` per schema, for every schema the server has, so it ignores the database filter and costs one query per database (dozens on the operator's server).
- The shell tree already holds the same catalog with the filter applied: `Tree::loaded_tables()` uses `shown` / `show_all`, and quick open (`Ctrl P`) reads it and loads shown schemas not yet loaded.
- The column pickers ("Pick a column", "Their column") and the rule pickers are `Button` + `PopupMenu` (`add_key.rs` around lines 525–800). The filter bar's column list (F12b) already uses a searchable `Select` with a `ColumnOption` item.
- Default and Type edit in a plain `InputState` (`structure/mod.rs`). gpui-kit's `InputState` accepts a `CompletionProvider` (`lsp_mut().completion_provider`, used by the SQL editor in `sql_editor/completion.rs`), but the SQL editor is a code-editor input; whether a single-line input shows the completion menu is not known yet.

#### Fix plan

Status: feedback collection only, nothing is built yet (operator, 2026-12-17). An item marked "Needs design" waits for the operator's screens on the Troupe canvas (`design.figcraft`); agents do not design it. The rest can be built once the operator says go.

| Item | Needs design | Why |
|---|---|---|
| 1. Terms | No | Same layout, only the words change. The two-line `ON DELETE` / `ON UPDATE` items wait with item 2. |
| 2. Add foreign key card | Built 2026-12-30 in F14 | New card layout: table dropdown in place of the inline list, searchable column pickers with types, two-line rule items, button text. The table list following the database filter is logic only and can go first. |
| 3. Type and Default | Built 2026-12-30 in F14 | A new control: searchable dropdown that takes free text, its "Use …" option, ordering, inline in a 28 px row. |
| 4. Sweep | Partly | SQL editor database and schema pickers, new table schema picker and filter operator picker reuse the filter bar's searchable `Select`: no design. Add index columns (chips) and the Databases to show search: built 2026-12-30 in F14. |

Build order once go is given: the no-design parts first (terms, the FK table list filter, the searchable `Select` swaps), then each designed part as its screens land. One branch, one commit per item, pushed only when the operator says so and once all pass, so CI runs as few times as possible (the operator's CI minutes are limited).

1. **Terms** (`words.rs`, headings in `list.rs` / `mod.rs` / `add_key.rs` / `review.rs`):
   - `default_text(default, nullable, dialect)`: `AutoIncrement` → `AUTO_INCREMENT` on MariaDB, `IDENTITY` on Postgres (`GENERATED … AS IDENTITY` in the tooltip); no default on a `NOT NULL` column → empty; `NULL` stays. Expressions (`current_timestamp()`, `nextval(...)`) and literals (`'A'`) stay as read.
   - `rule_text` is deleted; the rule columns in both key tables show `action.sql()` (`NO ACTION`, `RESTRICT`, `CASCADE`, `SET NULL`, `SET DEFAULT`), so `Whose` goes too.
   - The `ON DELETE` / `ON UPDATE` pickers in the Add card (operator, 2026-12-17: "each selection should have a description of what it technically does"): each item is two lines, the term and a muted one-liner, built with gpui-kit's `PopupMenu::menu_element_with_check` (custom item element, check mark kept). The closed button reads `ON DELETE CASCADE`. Only the actions the store accepts are listed (`Dialect::referential_actions()`; MariaDB has no `SET DEFAULT`). One-liners, in `words.rs` as `rule_help(action, event)`:
     - `NO ACTION`: ON DELETE "Rejects the DELETE while child rows exist, checked at the end of the statement (deferrable)"; ON UPDATE "Rejects the key UPDATE while child rows reference the old key, checked at the end of the statement (deferrable)".
     - `RESTRICT`: "Rejects the DELETE while child rows exist, checked immediately" / "Rejects the key UPDATE while child rows exist, checked immediately".
     - `CASCADE`: "Deletes the child rows" / "Updates the FK column in the child rows to the new key".
     - `SET NULL`: "Sets the FK column in the child rows to NULL". Disabled with "FK column is NOT NULL" when it is.
     - `SET DEFAULT`: "Sets the FK column in the child rows to its DEFAULT" (Postgres only).
     - On MariaDB `NO ACTION` reads "Same as RESTRICT in InnoDB (checked immediately)" and "(deferrable)" is dropped, since InnoDB has no deferred checks.
   - Tests: `words.rs` unit tests rewritten (each action has a one-liner per event, per store); `structure.rs` window tests that read labels updated; a window test opens the `ON DELETE` picker on a NOT NULL column and checks `SET NULL` is disabled. Negative checks: a test that reads `ON DELETE` / `CASCADE` fails on the old words; the disabled check fails with `SET NULL` enabled.
2. **Add foreign key card pickers** (`add_key.rs`; operator, 2026-12-17: the table search spills an inline list into the card, "why not use dropdown for table list?"):
   - Referenced table becomes a searchable `Select` (dropdown over the layout, search focused on open, items `db.table` on MariaDB / `schema.table` on Postgres, the current database or schema first). The inline search input and its list go.
   - Its items come from the shell (`Tree::loaded_tables()`, the filtered catalog quick open uses, loading shown schemas that are not loaded yet) instead of the card querying every schema itself. Hidden databases drop out, and opening the card costs no catalog queries when the tree is loaded.
   - Column and Referenced column become searchable `Select`s (reuse F12b's `ColumnOption`: name plus type, so a type mismatch shows before Review SQL).
   - `ON DELETE` / `ON UPDATE` stay plain dropdowns (5 options at most) with the term and its one-liner (item 1).
   - Tests: a window test on MariaDB with a database filter that shows one database, checking the table picker lists no table from a hidden one and lists the current database first; typing in each picker narrows it; the card's height does not change when the table picker opens. Negative checks: the old per-schema read lists the hidden table; the old inline list grows the card.
3. **Type and Default as searchable dropdowns that take free text** (`structure/mod.rs`, `list.rs`):
   - One control: a searchable `Select` with a custom delegate (`FreeText`) whose search prepends the typed text as the first option ("Use `int(10) unsigned`") when no option matches it exactly. Enter takes the highlighted option, so typing then Enter keeps what was typed. A throwaway probe confirms gpui-kit's `SelectDelegate` allows this before the real change; if it does not, the fallback is the input with a completion menu (`CompletionProvider`, as the SQL editor uses).
   - Type options: every type the store has, not a short list, since search makes a long list cheap. MariaDB: the numeric, string, date, JSON, spatial and enum/set types, with the common sized forms (`varchar(255)`, `decimal(10,2)`, `tinyint(1)`) at the top. Postgres: the built-in types plus the database's own enums and domains (read from `pg_type` when the tab opens), common ones at the top. The current type stays selected.
   - Default options: `NULL` (when `Nullable`), `CURRENT_TIMESTAMP` (date/time types), `AUTO_INCREMENT` (MariaDB) / `IDENTITY` (Postgres) (integer types), `''` (string types), `0` (numeric types), filtered by the column's type.
   - Picking `AUTO_INCREMENT` / `IDENTITY` sets `ColumnDefault::AutoIncrement` (a column attribute, not a default expression); picking `NULL` clears the default; typed text goes through the existing value/expression parse.
   - Tests: window tests that pick a type by search, type a free type (`int(10) unsigned`) and Enter, pick `AUTO_INCREMENT` and check the Review SQL, and type a free default. Negative check: the free-text option removed fails the free-type test.
4. **Sweep: every other picker that breaks the rules** (found by reading every `dropdown_menu`, `Select` and option list in `app/src`, 2026-12-17):
   | Where | Today | Fix |
   |---|---|---|
   | SQL editor toolbar, database picker (`sql_editor/mod.rs`) | `PopupMenu`, every database on the server | searchable `Select`, database filter applied, current first |
   | SQL editor toolbar, schema picker (Postgres) | `PopupMenu` | searchable `Select` |
   | Structure, new table's "in schema" picker (`structure/mod.rs`) | `PopupMenu` | searchable `Select`, database filter applied |
   | Structure, Add index columns (`add_index.rs`) | a button per column, all columns shown | searchable `Select` that adds a column to the ordered list; picked columns show as removable chips in order |
   | Filter bar, operator picker (`table_browser/mod.rs`) | `PopupMenu`, 13 operators | searchable `Select` (search by `LIKE`, `IS NULL`, `>=` …) |
   | Connection dialog, Databases to show (`connections/dialog.rs`) | checkbox list, no search | search box above the list |
   - Left as is: right-click menus (actions, not choices), store type (4), Redis new key type (5), the `ON DELETE` / `ON UPDATE` pickers (5).
   - Tests: one window test per row that types in the picker and checks the list narrows. Negative check: one of them against the old `PopupMenu`.

#### Open for the operator

- Redis "Expiry" → `TTL` (and any other term the sweep finds outside the Structure tab).
- Whether the four items ship as one PR (one CI run, the plan above) or split (more CI runs, smaller reviews).

### F14: Structure tab redesign

Feedback (operator, 2026-12-17, on `v0.4.0`): "I cannot quickly change or add a foreign key from this UI. This design is bad: usable, but not easier than the known apps. The goal of the design is to make life easier than the existing apps."

- Pain point seen: the column list's Key cell shows `FK → spi_rencanaaudit(ID)` but it cannot be clicked to change it, and a column without a key cannot get one from its row. Adding or changing a foreign key means scrolling to the "Points to other tables" section and filling the separate Add foreign key card, away from the column it belongs to.
- The redesign is the operator's, on the Troupe canvas. F13's items 2 and 3 (Add foreign key card, Type and Default controls) are folded into it, so they are designed together rather than patched one by one.
- Input for the design, not decisions: the common edits on a column (type, nullable, default, key, foreign key, comment) should each be reachable from the column's own row in one or two clicks; and each flow should be compared with how the apps the operator knows do it, and beat them on clicks and on finding things.

- Drafted at the operator's request and approved by the operator, 2026-12-22. Canvas row "Structure tab v3: edit everything from the column row", y=16900, frames `Structure v3 / 1` to `/ 3`.
  - The column list gets a Foreign key cell beside Key. Clicking it opens one search over `table.column` that lists `PRIMARY KEY` and `UNIQUE` columns, the suggested one first and type mismatches flagged. Enter drafts the key at once, with no Add button (operator, 2026-12-22): Review SQL still comes before anything runs.
  - The popover then shows the column pairs, `ON DELETE` / `ON UPDATE`, the constraint name, the check for rows without a match, "Open table" and "Remove foreign key". Clicking an existing key opens the same popover.
  - `/ 3` draws the pickers: Type and Default with free text, Key, the `ON DELETE` menu, Add index columns as ordered chips, and the search in Databases to show.
  - The Key cell adds `INDEX` or `UNIQUE` only: `SchemaChange` in `core` cannot change a primary key.

- [x] One click on a Foreign key cell opens the search; Enter drafts the key, and the popover shows its pairs, rules, name, rows without a match, "Open table" and "Remove foreign key".
- [x] An existing key opens the same popover, and a change of it is one change, which the server takes or refuses as a whole.
- [x] "Add column pair" makes composite keys, and a composite key shows on each of its columns.
- [x] Type and Default list what the store has and take typed text. The Key cell adds `INDEX`, `UNIQUE`, or an index with more columns.
- [x] Add index with ordered chips and a search. Databases to show with a search, "Select all N" and "Clear".
- [x] An edit leaves every part of the column or key that the user did not change, also when another session changed the table since it was read.
- [x] The Add foreign key card is gone. The Foreign keys section is a list.

#### F14 findings, 2026-12-30

Built on `wip/structure` from `101f3dc`, on headless Linux with Postgres 17.12 and MariaDB 11.8.10 in Docker. It holds `F13` items 2 and 3, the Add index chips and the Databases to show search.

- **Shape** (`app/src/table_browser/structure/`): one `Popover` with a typed `Content` (type, default, key, key search, key details, index) beside a cell or under Add index. `pick_list.rs` is the one list behind all of them. `candidates.rs` ranks what a column can point at, and `options.rs` holds the types and defaults; both are pure. Every pending change lives in the `Draft`. The popover holds only pairs that still lack a column, which no key can have.
- **Core**: `Draft::edit_foreign_key` gives a key the table has one `ChangeForeignKey { from, to }` card, as `AlterColumn` does for a column. Editing the key back drops the card. `CatalogTable.keys` lists the `PRIMARY KEY` and `UNIQUE` keys that a foreign key can point at, without partial, expression, deferrable or prefix indexes. `TableDetails.kind` tells a view from a table. `SqlDriver::named_types` reads Postgres enums and domains.
- **Catalog cost**: the search reuses the bulk read of quick open, so it costs no query per table. The keys are one more query per read, warm on 636 scratch tables 5 ms on MariaDB and 2 ms on Postgres, measured in the servers' own clients, not in the app.
- **Tests**: `structure_cells.rs` (18 window tests), the old card's tests in `structure.rs` moved to the popover, `database_filter.rs` (1 more), `ddl_conformance.rs` (5 more), and unit tests beside the pure modules. Both stores apply the SQL and read the catalog back.
- **Negative checks**: 23 fixes were removed one at a time and each made its test fail. Three tests passed without the fix at first and were made stricter: a press on the popover's own cell, a list taller than the room beside its cell, and the database filter, which holds in two places, so both had to go.
- **Found in the real app, not by the tests**, all fixed: the popover waited for the next key press before it showed, as a notify during a draw did not start another frame; the cell's tooltip covered the search box; `shipping_zones` was suggested before `zones`; an empty cell had no accessible name; the Foreign key column was outside the window at its first size of 1280 px.
- **Choices where the design is silent**:
  - Type, Default, Key and Foreign key open on one click, or Enter and F2. Name, Comment and Nullable keep the double click.
  - Tab puts the highlighted type or default into the search box, to change a part of it.
  - The Key cell reads `INDEX` for a column of a unique index over several columns, as only the set is unique.
  - Picking `IDENTITY` or `AUTO_INCREMENT` makes the column `NOT NULL`. On MariaDB `AUTO_INCREMENT` is off with "Column is not a key" or "Table has an AUTO_INCREMENT column".
  - A key of several columns fills our other columns by name. It is drafted once no column is missing, and closing the popover before drops it.
  - Their column belongs to one pair, so picking a taken one swaps the two pairs.
  - "Clear" in Databases to show unticks only the names that the search lists, as "Select all N" ticks only those.
  - A column in several keys first asks which one to open.
  - A view offers none of these cells. Its Postgres columns can still be renamed and commented.
- **Gotchas**: in Type and Default the typed text is the first option, so Enter on `st_tier` writes `st_tier`, not the enum `verify_st_tier`. A changed key is one change, but with a type change of its column it is a delete and an add, so Review SQL then shows three cards.
- **Open**:
  - A changed key can still be lost when a column in it also gets another type. The old key must go before the type changes, so Review SQL shows Delete, Change column and Add as three cards. On MariaDB, or on Postgres without "Run as one transaction", a refused add leaves no key, and the add stays in Review SQL. The same holds when the draft deletes a column or index and takes its name again. MariaDB takes the delete, the type and the add in one `ALTER TABLE` under another key name (measured), which would close this, but it makes one card of two changes.
  - On MariaDB a key that keeps its name cannot move to other columns while an index with that name is on the old ones. The server refuses it with 1061 and the old key stays. Another name for the key works.
  - Two keys that swap their names are refused, and both stay.
  - A key that keeps its name is checked and built twice on MariaDB, which takes longer on a big table. The time was not measured.
  - Another key on a column that is in a key already cannot be added from its row. A composite key can, from its other column.
  - `integer` to `bigint` is flagged as another type, though Postgres takes that key.
  - Not offered, though other clients do: `MATCH FULL`, `DEFERRABLE`, index methods, sort order, partial and expression indexes.
  - The three open decisions of `P11b` are as they were.
- **Changing a key without losing it** (later the same day). Before, a refused new key left the table with none: MariaDB commits each `ALTER TABLE`, and Postgres did the same without "Run as one transaction". Measured on MariaDB 11.8.10:
  - `DROP FOREIGN KEY a, ADD CONSTRAINT b ...` in one `ALTER TABLE` is taken or refused as a whole. Under the same name it always fails with 1005 / errno 121, also when only the case differs.
  - So a key that keeps its name takes two statements: to a temporary name with the new definition, then to its own. Only the first can meet rows without a match. Postgres takes one statement with the same name.
  - The temporary name is made from the key's name with a hash. Key names are unique in a MariaDB database, so it is free, and it fits 64 characters. If it is taken, the first statement fails and the old key stays.
  - The index that the server made for the key follows its name in each statement, so none is lost or left with the temporary name. When an index with the key's name does not cover the new columns, the second statement would fail with 1061. The first one then adds that index itself, so the server answers before the old key goes: it replaces an index it made on a prefix of the columns, and refuses any other.
  - When the second statement fails, the table has the new key under the temporary name. Review SQL says so, and the card then only renames it on the next Apply.
  - A delete of the old key's column or index, and `NOT NULL` on a column of a `SET NULL` key, run after the changed key, so a refused key stops them.
  - Tests: 6 in `ddl_conformance.rs` on both stores and 1 on MariaDB, 2 on both stores in `structure_cells.rs` (one of them new) and 1 on MariaDB, and unit tests of the draft. `a_refused_key_leaves_the_old_one` failed on both stores before the fix. 12 rules were removed one at a time and each made a test fail.
  - Screenshot: `docs/screens/f14-foreign-key-refused.png`.
- **Real app**: `krustctl recipe structure` passed (89 commands, Postgres). The MariaDB flows were driven by hand and read back with `SHOW CREATE TABLE`. Screenshots: `docs/screens/f14-*.png`.
- **Not checked**: Windows and macOS, MySQL 8, a real database of hundreds of tables in the app, and the whole workspace suite. `connections_ui::verify_checks_the_certificate_and_takes_a_ca_file` fails in this container with the dialog of `101f3dc` too, as in `P11b`.

#### F14 review findings, 2026-12-31

Two reviews of `F14` found 20 problems, on the same branch and stores. 18 are fixed, each with a test that fails without the fix. Two are open, below. Most were in core code from before `F14`, which one-click editing makes easy to hit.

- **What an edit lost, or took back**:
  - MariaDB restates the whole column in `CHANGE` and `MODIFY`. krust left out the expression of a generated column, `AUTO_INCREMENT` beside `INVISIBLE`, and `INVISIBLE`. Each is read and written back now (`ColumnDefault::Generated`, `ColumnInfo.attributes`). An attribute that krust does not know is written back as the server names it, so the server takes it or refuses the edit.
  - Not in the reviews, found while testing them: the column's own `CHECK` went too. A `json` column is `longtext` with ``CHECK (json_valid(`doc`))``, so an edit of its comment left a column that takes any text. `ColumnInfo.check` comes from `SHOW CREATE TABLE`, as `information_schema.check_constraints` keeps the old name of a renamed column. Another type goes without the check of `json`, and Review SQL lists that.
  - A changed Postgres key lost `DEFERRABLE`, `MATCH FULL`, the columns of `ON DELETE SET NULL (a)`, and its comment. They are in `ForeignKey.options`. A new name alone is `RENAME CONSTRAINT`.
  - Apply reads the table again. When the drafts do something else to it than Review SQL showed, nothing runs, the review shows them over what the table has now, and the error area says "The table changed on the server after it was read. Review the changes and apply again." An edit keeps what the user changed, and takes the rest from the server (`Draft::rebase`). It covers columns, moves, keys and indexes. A change in the moment between that read and the first statement is not seen.
- **What the server refused, or took and then failed on**:
  - `IDENTITY` on a table with rows: the card has a second statement, `SELECT setval(…)`, that starts the sequence past the highest value. The fix proposed in the review, with `pg_get_serial_sequence`, does not work on a `serial` column: it returns the old sequence, which the column still owns (measured). The statement finds the identity's own in `pg_depend`. The old sequence stays, unused, until the table goes.
  - A Postgres type change that needs a cast drops the default and sets it again for the new type. Text goes in as a plain literal, so one that does not fit is refused at once. Anything else is cast.
  - A key to its own table follows a rename of the column it points at (`Draft` knows its table).
  - Order beside a changed key: a deleted column waits with the deleted index over it, an added key runs last, and a type change of the column that a key to its own table points at waits for that key.
- **`runs_apart` and `waits_for_the_end_of` stay.** The simpler rule, to block Apply with "Apply the foreign key first", is not as good: a key that moves to a column of another type together with the type of its own column could then not be applied on MariaDB in either order.
- **Popovers and the connection dialog**:
  - A pair that loses its column to a new pair waits for another one, and the key stays as it was until then.
  - Tab stays in a popover that is one list. In Add index it goes to the next control.
  - "Current" in the Key cell stands beside an index over that column alone. A row is marked when the draft adds or deletes an index over its column, also when the cell reads the same.
  - The check of rows without a match uses the names the table has now, and does not run for a key with the ends it was read with.
  - Escape in the constraint name takes back what was typed and closes the popover. Every other way out keeps it.
  - Enter in a field of the connection dialog does what its primary button says, "Save" or "Save and connect". In the search of Databases to show, and while the footer asks about a delete or a host key, it does nothing. On a button it presses that button.
- **With panes, windows and grid selection** (merged into this branch, 2026-12-31): `ColumnInfo.generated` of the grid says that the server refuses a written value, and both drivers derive it from `ColumnDefault::Generated`, or from `GENERATED ALWAYS AS IDENTITY`. A Structure tab that moves to another window keeps its drafts, follows that window's object tree, and leaves an open popover behind.
- **Simplifications taken**: one `column_list` for `id` and `(id, region)`, `PickOption::current(bool)`, one `Draft::key_over_what_is_there` for the check and "Show N rows", one `index_name` for the Key cell and Add index (which gave a taken name before), a condition in `candidates.rs` that decided nothing, and a second copy of `load_catalog`.
- **Tests**: 12 more live tests in `ddl_conformance.rs` (49 in all), 12 more in `structure_cells.rs` (33 in all), 1 in `database_filter.rs`, and unit tests beside the code. 37 parts of the fixes were removed one at a time, and each made a test fail. `a_key_without_its_name_gets_it_on_the_next_apply` made its index after the structure was read, which the new check now finds, so it uses an index over the start of the column.
- **Open**:
  - MariaDB: an index that serves a key cannot be replaced in one Apply. The old one is deleted before the new one is added, and the server refuses that: `Cannot drop index 'f_fk': needed in a foreign key constraint` (1553). Nothing is damaged. Adding the new index first, in an Apply of its own, works. It was so before `F14`.
  - Column edits run in the order their cards were made. With `a` edited first, `b` renamed to `c` and `a` to `b` fails: `column "b" of relation … already exists` on Postgres, 1060 on MariaDB. So does a swap of two names, and on MariaDB `AUTO_INCREMENT` that moves to a column that was edited first (1075). The first statement fails and nothing is damaged. It was so before `F14`.
  - The same order on MariaDB: a rename of `a`, and then an edit of a column that is computed from `a` or has it in its `CHECK`. The rename runs and the edit fails with 1054. The next Apply works, as the server renames `a` in the expression.
  - **For the operator to decide**: one `ALTER TABLE` for a whole MariaDB draft. The server takes or refuses it as a whole. The review ran a drop and add of a key, a `CHANGE`, a dropped and added column and index as one statement, and also the swap of two names and the replaced index. It would close the two items above, the order beside a changed key, and "A changed key can still be lost" in the findings of 2026-12-30. It changes what the operator approved: Review SQL would show one statement for several cards, a failure would no longer name one card, and "MariaDB runs these changes one at a time" would go.
  - A generation or `CHECK` expression with a quote in a string (`'it\'s'`) is refused, with the reason: the server writes it with a backslash, which another `sql_mode` reads as the end of the string.
  - A Postgres key that is `NOT VALID` is checked over every row when it changes, and refused when one has no match.
- **Real app**: `krustctl recipe structure` passed (89 commands, Postgres). On MariaDB by hand, read back with `SHOW CREATE TABLE`: a `STORED`, a `VIRTUAL` and a `json` column renamed, a column that another session changed between the draft and Apply, and a rename beside an edit of the column computed from it. Screenshot: `docs/screens/f14-table-changed.png`.
- **Not checked**: MySQL 8, accounts with limited rights, partitioned tables, Postgres before 17, Windows and macOS.

#### Findings of the three features together, 2027-01-01

A review read panes and windows (`P3c`), grid bulk edits (`F7`, `F17`) and the Structure tab (`F14`) as one product and found four problems. All four were real: each failed in a window test first. Built and tested on Linux, on Postgres and MariaDB.

- **Structure dropped the pending changes to rows.** An apply built the Data view anew, and a renamed table loaded its tab again in every window. Both dropped the changes, their undo, the filter and the sort without a word, and a rename dropped the Structure draft too.
  - The Data view goes on now. `Edits::carry` (`core/src/sql/edit/carry.rs`) moves each change to its column's new name and its row's primary key. A new row keeps its id, so an apply that runs still finds it. Filter, sort, and an open cell or value editor follow too.
  - When the draft deletes a column that changes have values for, or a column of the primary key, Apply asks with the question for pending edits: "Discard 2 changes to orders?", "They wait for Review & apply. Applying drops their values in column note.", "Discard and apply". It asks after Apply has read the table again, so a column that someone else deleted counts. Cancel changes nothing.
  - What loses its place without a question is named in red over the Structure lists: a change made while the apply runs, or a column that went on the server in the meantime.
  - A rename of a table asks nothing, as every change fits. The Structure draft stays, and a drafted key to the table itself follows the name.
  - Undo of row changes ends at an apply that renames, adds, deletes or moves a column: its steps hold positions of the old columns. It goes on after any other apply and after a rename of the table. Undo in Structure ends at both.
- **A result went to a window that was gone.** After Escape during an apply and "Back to main window", the changes stayed pending, and the next Apply inserted the row again. A copy that still read its rows never happened. `TabBody::claim` now also reads the grid, both Reviews and the delete dialog of a Redis key, and says what a new view has to do. The S3 dialogs (delete, new folder) report without a window.
  - Found on the way, without any window: Escape during an apply, then Review & apply and Apply again, inserted the row twice. It shows the running apply now. The end of an apply also closed whatever dialog was on top; it closes its own.
- **The keyboard went back to the table it had left.** An open cell or Structure editor took it when a click elsewhere closed it. With two panes, Delete marked a row of the other table, `Ctrl V` pasted there, and typed SQL went nowhere. Enter, Escape and Tab keep it in the rows; a click leaves it where the user went.
  - The condition editor of the filter bar and the peek of a foreign key did the same after a press outside. The Structure popovers did not. The value editor is a dialog, and the inline editors of Redis and the S3 browser do not close on a click elsewhere, so they have no such case.
- **A section of Structure left the keyboard nowhere.** The menu gives it to the rows of the section it shows.
- **Acting on a table while its apply still runs wrote to the wrong column, or lost edits.** Escape leaves the dialog and the apply goes on. A second review found five cases by reading. All five were real and failed in a window test first.
  - The rule is in `app/src/table_browser/turn.rs`: a table tab runs one apply at a time, from the click until the tab has the new columns. Review SQL stays on "Applying…" until then too. `Structure::begin` gives the turn. Rows can still be edited meanwhile.
  - The other apply of the tab says "Nothing was changed: an apply of structure changes still ran on this table." in the place where Review shows why an apply stopped. So do "Rename table" and "Delete table" from the sidebar of any window. They are asked at the click on Apply, as the apply can start after the dialog opens.
  - The draft does not change under an apply of it. Undo, Redo, a menu or a click on a cell say so over the Structure lists, and no editor or popover opens. Before, two presses of `Ctrl Z` during "delete `status`, rename `status_new` to `status`" moved the edits of the old column to the new one.
  - A rename that began before the apply is safe without the turn: the calls of a connection run in order, so the apply finds no table with the old name and changes nothing.
  - What an apply did to the columns comes from the changes that ran, and stays (`Structure::behind`) when the read after it fails. Until a read succeeds no apply starts. Apply and Refresh read again.
  - An open Review & apply follows a renamed column or table in its SQL. Review SQL shows the changes that run while they run.
  - Text typed in an open cell whose column goes is staged first, so it counts as lost, and the rows get the keyboard. What an apply dropped is said over the rows too (`grid-notice`), not only in Structure. It leaves out a change only when the user agreed to lose that one. Before, the same number of changes in the same columns was enough.
  - A change to a row that is being applied stays pending, on the row as the table has it then. Before, it went when the apply ended. A new row that was inserted meanwhile has no known key, and a deleted one no row: a change to those goes and is named over the rows.
  - Two tabs of one table cannot exist: opening a table goes to its open tab, in any window (`open_tab_then`, `window_of`).
- **Tests**: `app/tests/window/while_applying.rs` (12) for acting during an apply, `app/tests/window/together.rs` (18), one each in `redis.rs` and `s3.rs`, and 7 unit tests in `core`. Each fix was taken out and a test failed. In `while_applying.rs` a lock of another session holds the apply, and a call on the app's own session holds the read after it. Focus events reach only the window in front, and no window is in front in a test until `window.activate_window()`. Without that an editor does not hear that it lost the keyboard.
- **Real app** (X11): all 11 recipes passed. `structure` got the kept change and the question, `panes-and-windows` the click from an open cell into the SQL editor. After the second review `structure` (now with an `ALTER TABLE` of 15 seconds and what a user does under it), `edit-rows`, `select-many` and `panes-and-windows` passed again. Screenshots: `docs/screens/together-structure-asks.png`, `together-rows-wait.png` and `together-late-change.png`.
- **Open**:
  - An apply that fails after Escape says nothing: its error is in the dialog that was closed. Nothing is lost, as its changes stay pending. Seen in the real app, where a lock held longer than the 5 seconds that DDL waits. It was so before these features.
  - Undo of a change that is being applied comes too late: the apply writes it, and the grid shows it.
  - Apply asks "Discard 1 change" for an edit under a row that is marked for delete, though the `DELETE` stays. The edit does go: Restore would have brought it back.
  - Review SQL that is open while another window renames the table keeps the old name, shown and run. Apply then says that the table no longer exists; opening it again helps.
  - A rename from the sidebar of a second window reports to that window. When the window closes before the rename ends, which needs a lock on the table, the tabs in other windows keep the old name. Their changes stay pending.
  - "Delete table" drops pending changes to it without a question, as before.
  - Review shows `NULL` for a column that was added after the change was made, until the change touches that column.
  - A type change of a primary key keeps the changes. If the server then writes the key in another way (`007` as `7`), the grid does not show them at the row; Review & apply still lists them.
- **Not checked**: Windows and macOS.

### F15: inline editors use smaller text than the cell they replace

Feedback (operator, 2026-12-17): editing a grid cell or a Structure cell shrinks the text, clearly smaller than the rows around it: a grid value (`KPI_PERUSAHAAN_APPROVAL`), a Structure type (`int(11)`) and a Structure column name (`WorkpaperID`). The Structure tab uses one editor for every column (Name, Type, Default, Comment), so all of them shrink; Name is drawn in the default font and Type and Default in mono, and the editor matches neither.

- Cause: both editors are built with `Input::new(..).xsmall()` (`table_browser/edit/mod.rs:83`, `table_browser/structure/list.rs:186`), which draws 12 px or smaller text in the default font, while the cells draw 13 px, and `Type` and number cells use the mono font. The Redis hash and list in-place edits (`redis/key_view.rs` around lines 1397 and 1583) use `.small()` and need the same check.
- Fix (no design needed): the editor takes the cell's font family, size and left padding, so the text stays put when editing starts. Grid cells: mono for the column kinds the grid draws in mono. Structure: mono in `Type` and `Default`.
- Tests: a window test per editor that reads the input's text style and the cell's and checks they match. Negative check: with `.xsmall()` back, the test fails.
- Screens: `docs/screens/f15-*.png` before and after.

### F16: Review changes dialog is too small, and has no search

Feedback (operator, 2026-12-17): "the modal needs more height; if it needs to be higher and wider, I don't mind. Also it needs search, in case they want to undo." Seen with 24 pending deletes on `tasklisttype`: the list shows about 3.5 changes at a time.

- Cause: fixed sizes. Grid Review (`table_browser/edit/review.rs`): dialog `w(px(740.))`, change list `max_h(px(280.))`, SQL preview `max_h(px(180.))`. Structure Review SQL (`table_browser/structure/review.rs`): `w(px(780.))`, list `max_h(px(300.))`, SQL `max_h(px(180.))`. They ignore the window size.
- Fix, size (no design needed): both dialogs size from the window: wide up to about 90% of the window (capped near 1200 px so lines stay readable), tall up to about 85%. The change list takes the height left over, and the SQL preview grows when opened. The header, the transaction checkbox and the buttons stay fixed, so Apply never scrolls out of view.
- Fix, search: a search input above the change list, the same control as the Structure tab's "Filter columns". It matches the primary key value, the change kind (`Delete`, `Update`, `Insert`) and any cell text in the change, and the header shows "8 of 24". Undo works on the shown changes. Whether there is also an "Undo shown" action for all matches is open for the operator.
- Needs design: no for the size. The search uses an existing control in an existing spot, so the operator can say whether a canvas frame is wanted first.
- Tests: a window test that opens Review with 24 changes in a large window and checks more than 3 are visible without scrolling; one that types a key value and checks only the matching change is listed and Undo removes it. Negative checks: the fixed `max_h` back fails the first; the search ignored fails the second.

### F17: grid quality of life that common database clients have

Feedback (operator, 2026-12-17): "there is no undo on the table. Why do I need to check one by one like various quality of life that is common?" The 24 deletes in F16 were made one row at a time and can only be taken back one by one in Review.

The list below is an audit, not the operator's list: every key binding in `app/src` (`KeyBinding::new`) and the grid's selection and edit code, read 2026-12-17, checked against what is common in desktop database clients. "Verified" means read in the code.

| # | Missing | Verified | Notes |
|---|---|---|---|
| 1 | Undo / redo of pending edits (`Ctrl Z`, `Ctrl Shift Z` / `Ctrl Y`) | Yes: no undo action or binding exists | One step per user action: a cell edit, a row delete, a row add, later a paste of many cells. Works in the grid and the Structure tab's drafts. Undo and Redo buttons in the "N changes" bar. |
| 2 | Selecting many rows or cells (`Shift` click / arrows for a range, `Ctrl` click to add, `Ctrl A`) | Yes: gpui-kit's `TableSelection` is one cell, one row or one column | Needs krust's own selection model on top of the table. Unlocks 3 and 4 and makes F7 (paste) useful. |
| 3 | Delete, Set NULL, Restore on all selected rows at once | Yes: `DeleteRow` takes the one selected row | Follows from 2. |
| 4 | Copy many cells or rows | Yes: `CopyCell` copies one cell or one row | Tab-separated, so it pastes into a spreadsheet. "Copy as" CSV / JSON / `INSERT` is the backlog item of the same name. |
| 5 | A key for Review & apply (`Ctrl S`) | Yes: no binding | Opens Review; Apply stays a click, or `Ctrl Enter` inside Review. |
| 6 | Duplicate row | Yes: the row menu has Add, Restore, Delete only | New pending insert with the row's values; the auto-increment / identity key left to the database. |
| 7 | Close tab (`Ctrl W`), next / previous tab (`Ctrl Tab`, `Ctrl Shift Tab`), reopen closed tab (`Ctrl Shift T`) | Yes: none bound in krust | |
| 8 | `Tab` / `Shift Tab` while editing moves to the next / previous cell and keeps editing | No: to check in the app | |
| 9 | Keys for Set NULL and Use default while a cell is selected | Yes: only the editor's button and the row menu | |

- Already planned, not repeated here: F7 paste, F3 value editor, F11 foreign key peek, "Copy as".
- Needs design: 1 and 2 partly (the buttons in the changes bar, how a range selection looks); the shortcuts themselves no.
  - Design approved by the operator, 2026-12-22. Canvas row "Grid: pick separate rows, bulk actions, undo and redo", y=20800, frames `Grid actions / 1` and `/ 2`. Undo and redo sit before the change count, and the tooltip names the step ("Undo delete 6 rows"). The footer shows the selection's actions with their keys. Block selection keeps the approved `F7` look.
- Item 1 (undo and redo) is built, 2026-12-25:
  - `core/src/history.rs` keeps up to 200 snapshots, each named after its step. Row edits (`Edits::step`) share their entries through `Arc`, so a step copies no rows. Structure drafts use the same type.
  - One step per user action: cell edit, Set NULL, Use default, delete, restore, add, duplicate, Revert, Undo in Review, Discard, and every Structure draft. Undo and Redo buttons sit before the change count with the step in the tooltip.
  - An apply clears the steps, also a partial one, so undo never brings back a change the table has. An open cell editor keeps its own text undo.
  - Negative checks: without the clear on apply, or with card ids reused after an undo, a test fails.
  - Screenshot: `docs/screens/f17-undo.png`.
- Items 2 to 4 (selection and bulk actions) are built, 2026-12-30. The findings are under `F7`. Two notes for this section:
  - Each bulk action is one step, named with its size (`Undo delete 6 rows`). `Ctrl D` duplicates; `Ctrl Shift D` still does too.
  - After Delete the rows stay selected, tinted red, so Delete again restores them, as the footer says then. When the grid does not hold every selected row it cannot tell that all are marked, so the footer keeps saying Delete and "Restore rows" is in the menu. The frame `Grid actions / 2` shows them without a selection.
- Suggested order: 1 (undo), then 2 to 4 (selection and bulk actions), then 5 to 9 (small bindings, one commit each).
- Tests: each binding gets a window test, and undo gets one per kind of step (edit, delete, add) plus redo. Negative checks as usual.

### F18: SQL editor shortcuts that code editors have

Feedback (operator, 2026-12-17): "`Ctrl D` to select the next occurrence of the word, like VS Code or other code editors, is not there. It hurts the UX when there are common shortcuts for such things."

Audit, 2026-12-17: the key bindings of gpui-kit's code editor (`gpui-base` `src/input`) plus krust's own (`Ctrl Enter`, `Ctrl Shift Enter`, `Ctrl /`, `Ctrl Space` for completions), against VS Code's defaults, which most developers know.

- Already there (gpui-kit): undo / redo, select all, word moves and word selection, find (`Ctrl F`) and replace (`Ctrl H`), indent / outdent, and several cursors with `Ctrl Alt Up` / `Down`. The editor keeps many selections and has a public `add_selection`, so the items below need no change in gpui-kit.

| # | Missing | VS Code key | Notes |
|---|---|---|---|
| 1 | Select next occurrence | `Ctrl D` | No selection: select the word at the cursor. Then add the next match after the last selection, wrapping at the end; whole word when it started from a word. `Ctrl K Ctrl D` skips the last one. |
| 2 | Select all occurrences | `Ctrl Shift L` | |
| 3 | Add a cursor with the mouse | `Alt` click | To check in the app: not found in the bindings. |
| 4 | Select line | `Ctrl L` | Repeat extends to the next line. |
| 5 | Delete line | `Ctrl Shift K` | |
| 6 | Move line up / down | `Alt Up` / `Alt Down` | |
| 7 | Copy line up / down | `Shift Alt Up` / `Down` | gpui-kit binds these to add a cursor; krust rebinds them to copy line, since `Ctrl Alt Up` / `Down` already add cursors. |
| 8 | Cut / copy the line when nothing is selected | `Ctrl X` / `Ctrl C` | |
| 9 | Go to line | `Ctrl G` | |
| 10 | Format SQL | `Shift Alt F` | Needs a SQL formatter (a crate or krust's own); open, not decided. |

- macOS: `Cmd` in place of `Ctrl` as usual.
- Needs design: no, all are keys. Each new key gets an entry in Settings > Keyboard (`app/src/settings/shortcuts.rs`) so it can be found. The same goes for F17's grid keys.
- Order: 1 and 2 first (the reported pain), then 4 to 9, then 3 after checking it in the app, and 10 once a formatter is chosen.
- Tests: a window test per key on a known text (for example `Ctrl D` three times on `id` in `select id from t where id = 1 and id > 0` gives three selections, and typing replaces all three). Negative checks as usual.

### F19: SQL in Review has no syntax highlighting

Feedback (operator, 2026-12-17): the "SQL that will run" preview in Review is plain text, while the SQL editor colors SQL.

- Cause: both Review dialogs draw the SQL as one plain `div` per line in the mono font (`table_browser/edit/review.rs` around line 540, `table_browser/structure/review.rs` around line 925). The SQL editor uses gpui-kit's `EditorState` with `.language("sql")` and krust's highlight theme (`theme.rs`, `editor_theme()`).
- Fix (no design needed): the preview becomes a read-only `EditorState` (`.language("sql")`, `.readonly(true)`, no gutter), so it gets the same colors as the editor, plus text selection and the editor's own copy. Same font size as the SQL editor. The `-- values: '7'` comments color as comments. Sized by F16 (grows with the dialog).
- Anywhere else SQL is shown as text gets the same check during the build (the Redis console shows command output, not SQL, and stays as is).
- Tests: a window test that opens Review and checks the preview is a read-only SQL editor holding the SQL (exact text kept, so the existing SQL-text tests still pass). Negative check: the old `div` preview fails it.

#### Tier 1 quick wins findings, 2026-12-25

Built on local branch `tier-1-quick-wins` from `main` on headless Ubuntu 24.04 with Docker Postgres 17.12, MariaDB 11.8.10, Redis 7.4.9, MinIO, SSH bastion, and `pg_private`.

- **Measured test suite**: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `KRUST_LIVE=1 cargo test --workspace -j 2` all pass: **471 passed, 0 failed, 0 ignored** (73 `app` lib, 123 `app` window, 198 `krust-core` lib, 4 `connections`, 19 `ddl_conformance`, 5 `redis_live`, 28 `sql_conformance`, 8 `sql_query`, 8 `sql_reconnect`, 1 `ssh_reopen`, 2 `ssh_tunnel`, 2 `update`).
- **Commits and negative checks**:
  - `be1c419` (CI & Dependabot): `.github/dependabot.yml` interval changed from `weekly` to `monthly`; `.github/workflows/release.yml` skips packaging jobs when `github.actor == 'dependabot[bot]'`.
  - `76a9162` (`F15` inline editor text size): Data grid, Structure, and Redis inline inputs match cell font family (Geist vs JetBrains Mono), 13 px text size, row height, and left padding via `Styled::h_full` (avoiding `Input::h_full` shadowing). Negative check: restoring `.xsmall()`/`.small()` failed all 6 new typography/padding tests (glyph widths 31.5 px vs 39 px, 25.2 px vs 31.2 px, 80.85 px vs 79.2 px).
  - `482bce6` (`F16` + `F19` + long SQL lines): Shared `review_dialog_width` / `review_dialog_max_height` / `review_sql_height` / `new_sql_preview_editor` in `app/src/table_browser/mod.rs`. Both Grid Review and Structure Review size from the window (up to 90% width capped at 1200 px, 85% height), filter changes by text with original-index Undo and `"M of N"` counts, and render SQL in a read-only soft-wrapping `EditorState` with `.language("sql")` and no line-number gutter. Negative check: restoring `.max_h(px(280.))` on `#review-changes` failed `review_dialog_sizes_from_window_filters_changes_and_highlights_sql`.
  - `3531e79` (`F17` items 5–9 + New table name focus): Added `Ctrl/Cmd+W`, `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl/Cmd+Shift+T` (reopen closed tab restoring SQL text), `Tab`/`Shift+Tab` cell stepping while editing, `Set NULL` (`Ctrl/Cmd+Shift+Backspace`), `Use default` (`Ctrl/Cmd+Alt+Backspace`), `Duplicate row` (`Ctrl/Cmd+Shift+D` + cell menu, leaving auto-increment/identity PKs as `DEFAULT`), `Ctrl/Cmd+S` (Review), `Ctrl/Cmd+Enter` (Apply in Review when `can_apply`), Settings > Keyboard entries, and fixed New table name focus by closing the palette dialog before emitting the chosen action and keeping `Shell::show_tab` from stealing focus from a newly focused tab. Negative check: commenting out `KeyBinding::new("tab", NextCell, Some("CellEditor > Input"))` failed `grid_shortcuts_step_cells_set_null_duplicate_and_apply_review`.
  - `8052fa4` (`F18` items 1–9): Added pure text-editing primitives in `core/src/sql/query/editing.rs` and wired `Ctrl/Cmd+D`, `Ctrl/Cmd+Shift+L`, `Ctrl/Cmd+L`, `Ctrl/Cmd+Shift+K`, `Alt+Up/Down`, `Shift+Alt+Up/Down`, empty-selection `Ctrl/Cmd+C`/`X` (whole line), inline `Ctrl/Cmd+G` Go to line bar, and `Alt+Click` entry in Settings > Keyboard. Negative check: commenting out `ctrl-d`/`cmd-d` failed `sql_editor_multi_cursor_line_and_goto_shortcuts` (`left: 1, right: 3`).
  - `7fdd8ea` (`F13` database terms & FK table filter): Replaced made-up Structure wording with `AUTO_INCREMENT`/`IDENTITY`, `Nullable`, `Foreign keys`, `Referenced by`, `ON DELETE`/`ON UPDATE`, `NO ACTION`/`RESTRICT`/`CASCADE`/`SET NULL`/`SET DEFAULT` with per-dialect technical one-liners (`rule_help`), disabled `SET NULL` on `NOT NULL` columns, and made `AddKey` read tables from the filtered `ObjectTree` (current schema first, hidden databases excluded). Negative check: passing `None` for `sql_tree` in `Structure::open_add_key` failed `add_key_respects_database_filter_and_disables_set_null_on_not_null` against a real scratch hidden MariaDB database (earlier test against `mysql` passed falsely because `MariaDbDriver::schemas()` already omits system schemas).
  - `787ef15` (`F13` no-design searchable `Select` swaps): Replaced `PopupMenu`s with searchable `Select` for SQL editor database and Postgres schema pickers (current first, synced via snapshot/nonce in `render`), Structure new-table "in schema" picker (respecting `ObjectTree::visible_schemas()`), and Filter bar operator picker (matching both labels and SQL keywords like `LIKE`, `IS NULL`, `>=`, `!=`, `IN`). Negative check: setting `.searchable(false)` on `op_select` failed both Postgres and MariaDB `typing_in_the_column_list_narrows_it_and_a_click_picks_the_column` (`typing IS NULL should filter out '='`).
  - `199548c` (Quick Open column search): Added lazy per-schema bulk column loading (`SqlDriver::catalog_tables`) on `ObjectTree`, `EntryKind::Column` (`columns-3` icon) and `Pick::OpenColumn`, omitted columns when query is empty, gated `table.column` matching on queries containing `.`, ranked non-column entries ahead of columns within each match tier (preventing `"bt"` from matching `c_bit` over `big_table`), and added `TableBrowser::focus_column` to scroll and select the picked column. Negative check: commenting out `tree.load_visible_columns(cx)` in `Shell::open_quick_open` failed `quick_open_searches_column_names_and_focuses_the_column`.
- **Deviations & open items**:
  - `Ctrl+K Ctrl+D` (`F18` item 1) was intentionally skipped because `Ctrl+K` opens Quick Open immediately (`Shell` spec and `quick_open.rs` tests).
  - `F18` item 10 (`Shift+Alt+F` Format SQL), `F16` "Undo shown", `F13` Redis `TTL` wording, and the designed items (`F14`, `F13` items 2–3 & Add index chips / Databases to show search, `F17` items 1–4, `F7`, `F11`, `F12`, `F3`) remain open.
  - Headless Linux run: no Windows real-app screenshots (`docs/screens/`) were captured yet.

## What stays unproven

- GPUI fit. `S0` runs first and names the fallback.
- The text cell method passed on Postgres in `P1` and on MariaDB 11.8 in `P2`. MySQL 8 has not run.
- The perf limits in `P4` are targets, not measurements. `P0` measures the baseline first.
- CI passed on Windows and Linux (PR #1 and PR #6), including the live Postgres, MariaDB, and SSH suites on Linux, and Release packaging passed on Windows, macOS, and Ubuntu 22.04. The macOS and Linux installers have not been installed or run yet.
