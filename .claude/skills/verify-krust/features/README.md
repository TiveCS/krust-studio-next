# krust verification map

This directory is the maintained source for verifying what a user does in krust. Read the index before driving the app, then use the matching feature file as the recipe.

## Baseline preconditions

- `krustctl up` has started the run, and `krustctl doctor` prints no `FAIL`.
- The connections `verify-postgres`, `verify-mariadb`, `verify-redis` and `verify-s3` are saved and not Production.
- Each recipe makes the table, key or bucket it needs, named `verify…`, and removes it. Never change `type_matrix` or `big_table`: the seed and other tests rely on them.
- Never drive a krust that this run did not start.

## Driving conventions

- Start a recipe from a fresh `krustctl up`. Tabs that an earlier recipe left open add controls with the same names.
- Every command in a `Driving it with krustctl` section runs as it stands, in order. `krustctl recipe <name>` runs exactly those.
- Name controls by accessible name, and add `--role` when a name appears twice.
- Wait for a control, never for a time.

## Proof and skip reporting

- A step passes when its `wait` or `--is` passes. A screenshot alone proves nothing.
- A change to data is proved past krust, with `krustctl pg`, `redis` or `s3`.
- Record the feature, the entry point and the run's folder with every artifact.
- Report an entry point that was not driven as not verified, with the reason.

## Feature entry contract

Each file has an H1, one paragraph on what the user sees, and four H2 sections in this order: `Sub-features`, `How to get to it (user POV)`, `Driving it with krustctl` and `Gotchas`. A step is one line: `- **Title.** What the user does.`, then its commands in backticks, then what shows. Keep code details out.

## Features

- [Edit rows](./edit-rows.md) covers inline edits, deletes, undo and redo, and Review & apply on Postgres.
- [Copy cells](./copy-cells.md) covers copying a cell and a row, also after clicks outside the grid.
- [Select many cells and rows](./select-many.md) covers blocks and picked rows, bulk copy, paste past the end, moving rows, delete, restore and duplicate on Postgres.
- [Filter bar](./filter-bar.md) covers mixed `AND` and `OR` conditions, groups, editing a chip and a bad value on Postgres.
- [Foreign keys](./foreign-keys.md) covers peeking at a referenced row, picking another one by searching, typed keys and composite keys on Postgres.
- [Run SQL](./run-sql.md) covers a query tab, its results and a server error.
- [S3 objects](./s3-objects.md) covers a new bucket, upload by drop, a taken name, a presigned URL and delete.
- [Panes and windows](./panes-and-windows.md) covers split panes, dragging tabs, a tab in its own window, closing, reopening and a restart on Postgres, and two windows on one Redis connection.
- [Redis keys](./redis-keys.md) covers opening a key, saving a new value and the command console.
- [Structure](./structure.md) covers a column's type, default, key and foreign key from its own row, composite and changed keys, and Review SQL on Postgres.
- [Value editor](./value-editor.md) covers reading and editing long text and JSON from a cell, a Redis value and a query result.

Not mapped yet: new, renamed and deleted tables, quick open, Settings, the connection dialog, MariaDB, SSH tunnels and Production guards.
