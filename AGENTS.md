# krust: rules for coding agents

krust is a desktop data studio in Rust and GPUI for Postgres, MariaDB, Redis and S3. Read `docs/plan.md` before you change anything. It holds the decisions, the UI spec, every PR with its findings, and the "MVP status" list of open items. `README.md` explains how to build, run and test.

## Work

- Start at "Handover" in `docs/plan.md`. Its first block is the current state: what is on `main`, what is open (as of 2026-12-25: `F7`, `F11`, `F12`, `F14`, `F3` and `F17` items 2 to 4 designed and approved, not built; `P7` and `P3c` planned; all of it waits for the operator's go), the operator's decisions, and any items waiting on approval. One PR is one change with its own evidence.
- Branch from `main` and open the PR against `main`. Stack on another branch only when your PR needs code from one that is still open, and then say so in the PR.
- Ask the operator before anything public or hard to undo: pushing tags, publishing a release, or building an item the plan marks as waiting for approval (for example `P11`'s UI).
- When a PR lands, tick the boxes you verified in its plan section and add a short "<PR> findings" block: what was measured, deviations, gotchas, and what stays open. Keep the "MVP status" list current.
- Commit in small slices that each build and pass, so a cut-off loses nothing. Never push to `main` and never force-push.
- The operator's GitHub Actions minutes are limited. Do not push after every commit or keep asking to push: work on a local branch, batch the commits, and push when the operator says so or the PR is ready. A push that changes only Markdown, `docs/**` or `design.figcraft` runs no CI.
- Feedback rounds are for collecting, not building: record each item in `docs/plan.md` (the feedback, the cause found in code with file and line, the fix, whether it needs design, tests) and build only when the operator says go.
- Check a new test catches the bug: remove the fix, see the test fail, put the fix back. Note this in the findings.

## Build and test

- The toolchain is pinned to rustc 1.100.1 in `rust-toolchain.toml`. `gpui-kit` 0.13 does not build on older compilers.
- Before every commit run these:
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - The tests the change touches, for example `cargo test -p krust-core --lib`, `cargo test -p app --test window settings::`, or `KRUST_LIVE=1 cargo test -p krust-core --test sql_conformance`.
- Once per PR, after the last code change and before you push for review, run the whole suite: `KRUST_LIVE=1 cargo test --workspace -j 2`. A PR that changes only docs, screenshots, Markdown or the design canvas (`design.figcraft`) skips the suite and the checks above, and CI skips it too (`paths-ignore` in `.github/workflows/ci.yml`). Without `-j 2`, linking the GPUI test binaries in parallel can run out of memory on Windows (LNK1102). CI runs it again on Windows and Linux.
- Live tests run only with `KRUST_LIVE=1` and need the dev databases. Start them with `podman compose -f dev/compose.yaml up -d --wait`, and check them with `bash dev/check.sh`. On Windows run it with Git Bash (`"C:\Program Files\Git\bin\bash.exe" dev/check.sh`); plain `bash` can resolve to WSL, which cannot see the Podman containers. The ports and dev passwords are listed in `dev/compose.yaml`.
- A test that writes to a database creates its own scratch table and drops it. Never change the seeded `type_matrix` or `big_table`.
- Window tests use gpui-kit's test support (`app/tests/window/common/mod.rs`). They build into one test binary, `window`, because each test binary links GPUI again and its debug info takes ~300 MB (even with `line-tables-only` on dependencies in `Cargo.toml`). Add a new window test file as a module in `app/tests/window/main.rs`, not as a file directly under `app/tests/`. Run one file with `cargo test -p app --test window row_editing::`. When you need the real app, run it with `KRUST_CONFIG_DIR` set to a temp folder so the operator's connections stay untouched. Drive only the krust window, never the real mouse or keyboard. Save screenshots under `docs/screens/<pr>-*.png`.
- To drive the real app as a user does (focus, clipboard, file drop, screenshots), use the `verify-krust` skill in `.claude/skills/verify-krust/`. It runs on Linux on a private display. When a change alters a control's name or a flow that its `features/` map covers, update the map in the same PR.
- Window test gotchas:
  - Window tests run with accessibility on, so two elements with the same id panic with `Duplicate a11y node id`. A gpui-kit `Label` takes its id from the line that creates it: give labels made in a loop or by a helper an `.id(...)` of their own.
  - `window.try_find(id)` only finds elements that call `.test_support()` after `.id(...)`.
  - Effects such as input change subscriptions run after `cx.update_window` returns. Check their result in a later `common::settle(...)`, not in the same closure.
  - The title bar is not painted on the test platform; read such state from the view (for example `Shell::breadcrumb`).
  - The tab strip scrolls to the active tab, so older tabs can be out of view; scroll `tab-strip` before clicking one.
- Don't edit source files while a build or test of the same crate runs; the result then belongs to neither version.
- GPUI test builds leave tens of GB of stale artifacts in `target/debug/build/app`. Run `cargo clean -p app -p krust-core` when the disk runs low.

## Code

- `core` (package `krust-core`) holds drivers and domain logic and has no UI types. `app` holds the GPUI views. Database work runs on the tokio runtime in `core` (`krust_core::spawn`) and returns to GPUI tasks.
- Depend on `gpui-kit = "=0.13.0"` only. It re-exports GPUI. Never add the `gpui` crate as well, because it pulls in a second, incompatible copy.
- Cell values travel as text. Filters and edits compile to parameterized SQL; user values never go into a SQL string, and identifiers go through the dialect's quoting function.
- Pending edits are keyed by primary key, never by row position.
- Passwords and keys go to the OS keychain through `core/src/connections`. They never go into `connections.json`, logs or test output.
- `Window::request_animation_frame` panics outside a draw; call it from `render`. gpui-kit `Label` ignores a parent's text color, so set the color on the label itself.
- UI: dark only, compact (28 px rows, 13 px text), using the Krust colors from the UI spec. Follow "UI rules" below.

## UI rules

krust is a tool for developers. These rules hold for every screen and every agent that builds one, and they override any older wording in `docs/plan.md`.

"Easy to understand" is about the UI: layout, flow, what is clickable, what is selected, what will happen next, search, and clear feedback. It never means simplifying the technical content. The user is a developer: database terms, SQL, types and errors stay technical and exact.

- Database concepts keep the database's own terms. Write `AUTO_INCREMENT` (MariaDB) or `IDENTITY` (Postgres), `NULL` and `Nullable`, `ON DELETE` / `ON UPDATE`, `CASCADE`, `RESTRICT`, `SET NULL`, `NO ACTION`, primary key, foreign key, index, constraint, collation, transaction, and column types as the server names them. Never translate them into made-up phrases such as "Next number", "Can be empty" or "Block the delete".
- App actions are short verbs: "Add column", "Review SQL", "Apply", "Remove item". A button never shows a raw store command (`LREM`), but a value or a setting that is a database term stays that term.
- No explanatory notes or hand-holding text in the UI. A control speaks for itself; use a tooltip only when space is tight.
- An option whose effect is not obvious from its term alone shows the term first and one short muted line under it, written in technical terms. For example the `ON DELETE` picker lists `CASCADE` with "Deletes the child rows" and `RESTRICT` with "Rejects the DELETE while child rows exist, checked immediately", and the button shows `ON DELETE CASCADE`.
- The bar is "easier than the apps the user already knows", not "usable". A common edit is done where the data is shown, in one or two clicks (for example a foreign key is added or changed from the column's own row), not in a separate section the user has to scroll to.
- A dialog that lists the user's content (pending changes, SQL, results) sizes from the window, not a fixed small box, and a list in it that can grow long gets a search box.
- Before building or designing a feature, list what the common database clients offer for it (undo, multi-select, keyboard shortcuts, copy and paste, bulk actions) and build those in, or record in `docs/plan.md` why not. The operator should not have to find missing basics one by one.
- SQL shown anywhere (previews, Review, history) uses the SQL editor's highlighting, read-only where it cannot be edited. Never plain text.
- An inline editor keeps the font family, size and padding of the cell it replaces, so the text does not move or shrink when editing starts.
- Design from the user's pain point, not from "it works": picture the real database (hundreds of tables, 50+ columns, dozens of databases) and ask how fast the user finds the thing they want.
- Choosing one value from more than 5 options is a searchable dropdown: a `Select` with search on (as in the filter bar's column list), the search box focused when it opens. A plain `PopupMenu` is only for 5 or fewer fixed options, or for right-click action menus.
- A picker is a dropdown that opens over the layout. Never an inline list that pushes the form open (as the first Add foreign key card did with its table search).
- A field with common values but free input is a searchable dropdown that also takes what you type: the common values are listed and filtered, and the typed text is offered as the first option when it matches none (Type offers the store's types, Default offers `NULL`, `CURRENT_TIMESTAMP`, `AUTO_INCREMENT` / `IDENTITY`).
- A multi-pick from a long list (index columns, databases to show) gets a search box above the list.
- The operator designs new screens and controls on the Troupe canvas (`design.figcraft`). If you cannot open the canvas, look at the exported screens in `docs/design/` before you build one. An agent does not invent a new layout or control: it marks the item "Needs design" in `docs/plan.md` and waits. Words, data and logic changes inside an existing layout, and reusing an existing control, need no design.
- Lists follow what the user chose to show: a database or schema hidden by the connection's database filter stays out of every picker and search, and the current database or schema comes first.
- Offer only what the store can do. For example a Postgres foreign key cannot point to another database (only another schema), while MariaDB can point to another database on the same server.
