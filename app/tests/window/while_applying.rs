//! What a user does to a table while a slow apply still runs: no pending
//! edit lands in another column, and none goes without a word. A lock of
//! another session holds the apply back, and Escape leaves its dialog.

use std::{path::Path, sync::Arc};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, TestAppContext, Window, test::TestWindowExt as _,
};

use krust_core::sql::SqlDriver;

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell_id, label, live, settle},
    panes::{menu, step, tab_id},
    structure::{self, DropTable, NAME},
    together::{apply_rows, change, open_items, shown, some, view},
    windows::popped_one,
};

/// Every DDL statement waits for this lock. Reads and row edits do not.
const HOLD_DDL: &str = "BEGIN; LOCK TABLE {table} IN ACCESS SHARE MODE";
/// Writes to rows wait for this one. Reads do not.
const HOLD_ROWS: &str = "BEGIN; LOCK TABLE {table} IN EXCLUSIVE MODE";

/// A table with `status` and the column that will take its name.
fn statuses(prefix: &str) -> Scratch {
    Scratch::create(
        prefix,
        "id int PRIMARY KEY, status text, status_new text",
        "INSERT INTO {table} VALUES (1, 'old one', 'new one'), (2, 'old two', 'new two')",
    )
}

fn open(cx: &mut TestAppContext, dir: &Path, table: &Scratch) -> Fixture {
    let fixture = common::open_table_fixture(cx, dir, Store::Postgres, &table.name, false);
    step(cx, fixture.window, |window, _| window.activate_window());
    fixture
}

/// Drafts that `status` goes and `status_new` takes its name.
fn draft_the_swap(cx: &mut TestAppContext, window: AnyWindowHandle) {
    view(cx, window, "view-structure");
    let row = structure::row_of(cx, window, "status");
    delete_column(cx, window, row);
    let row = structure::row_of(cx, window, "status_new");
    structure::edit(cx, window, row, NAME, "status");
    assert_eq!(shown(cx, window, "structure-pending"), "2 changes");
}

fn delete_column(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) {
    let cell = cell_id(row, NAME);
    structure::menu(cx, window, "structure-columns", cell, "Delete column");
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &'static str) {
    step(cx, window, |window, cx| window.press(key, cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, target: &'static str) {
    step(cx, window, |window, cx| window.click(target, cx));
}

/// Applies the drafts of Structure and leaves the dialog. The apply goes on
/// until `table` runs `COMMIT`.
fn start_structure(cx: &mut TestAppContext, window: AnyWindowHandle, table: &Scratch) {
    click(cx, window, "structure-review-open");
    table.run(HOLD_DDL);
    structure::apply_review(cx, window);
    press(cx, window, "escape");
    settle_waiting(cx, window, table);
}

/// Waits until a statement waits for the lock on `table`.
fn settle_waiting(cx: &mut TestAppContext, window: AnyWindowHandle, table: &Scratch) {
    settle(cx, window, LIVE_WAIT, |_, _| {
        let waiting = "(SELECT count(*) FROM pg_locks \
                       WHERE NOT granted AND relation = '{table}'::regclass)";
        table.rows(waiting, "1")[0] == some(&["1"])
    });
}

/// Opens Review & apply with its SQL shown.
fn open_review_sql(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "review-open");
    if shown(cx, window, "review-sql").is_empty() {
        click(cx, window, "review-sql-toggle");
    }
}

/// The app's own session, where each call waits for the one before it.
fn session(cx: &mut TestAppContext, fixture: &Fixture) -> Arc<dyn SqlDriver> {
    cx.read(|cx| {
        let id = fixture.state.connections.read(cx).list()[0].id.clone();
        fixture
            .state
            .sessions
            .read(cx)
            .sql(&id)
            .expect("it is open")
    })
}

/// Waits until Data has exactly `columns`.
fn settle_columns(cx: &mut TestAppContext, window: AnyWindowHandle, columns: &[&str]) {
    view(cx, window, "view-data");
    settle(cx, window, LIVE_WAIT, |window, _| {
        let sort = |at: usize| label(window, ("th", at + 1));
        columns
            .iter()
            .enumerate()
            .all(|(at, name)| sort(at) == format!("Sort by {name}"))
            && sort(columns.len()).is_empty()
            && common::cell(window, 0, 1).is_some()
    });
}

fn says(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str, text: &str) {
    settle(cx, window, LIVE_WAIT, |window: &mut Window, _| {
        label(window, id) == text
    });
}

const STRUCTURE_RUNS: &str =
    "Nothing was changed: an apply of structure changes still ran on this table.";
const ROWS_RUN: &str = "Nothing was changed: an apply of changes to rows still ran on this table.";
const NOT_READ: &str = "Nothing was changed: the structure of this table changed and has to be read \
     again first.";

#[gpui_kit::test]
fn undo_during_a_structure_apply_moves_no_edit_to_another_column(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = statuses("wa_undo");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), &table).window;
    change(cx, window, 0, 2, "edited");
    draft_the_swap(cx, window);
    click(cx, window, "structure-review-open");
    table.run(HOLD_DDL);
    structure::apply_review(cx, window);
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("discard-dialog").is_some()
    });
    click(cx, window, "discard-confirm");
    press(cx, window, "escape");
    settle_waiting(cx, window, &table);
    press(cx, window, "ctrl-z");
    press(cx, window, "ctrl-z");
    assert_eq!(shown(cx, window, "structure-pending"), "2 changes");
    assert_eq!(
        shown(cx, window, "structure-error"),
        "The draft did not change: an apply of it still ran."
    );
    table.run("COMMIT");
    settle_columns(cx, window, &["id", "status"]);
    assert_eq!(shown(cx, window, "pending-count"), "");
    assert_eq!(shown(cx, window, cell_id(0, 2)), "new one");
}

#[gpui_kit::test]
fn undo_during_a_rename_keeps_the_edits_of_the_column(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_rename");
    let window = fixture.window;
    change(cx, window, 0, 3, "kept");
    view(cx, window, "view-structure");
    structure::edit(cx, window, 2, NAME, "remark");
    start_structure(cx, window, &table);
    press(cx, window, "ctrl-z");
    // No editor opens on a draft that cannot change.
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .double_click(cell_id(2, NAME), cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-editor").is_none());
    })
    .unwrap();
    table.run("COMMIT");
    settle_columns(cx, window, &["id", "name", "remark", "qty"]);
    assert_eq!(shown(cx, window, "pending-count"), "1 change");
    apply_rows(cx, window);
    assert_eq!(table.rows("remark", "id")[0], some(&["kept"]));
}

#[gpui_kit::test]
fn changes_to_rows_wait_for_a_structure_apply(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = statuses("wa_rows");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), &table).window;
    draft_the_swap(cx, window);
    start_structure(cx, window, &table);
    view(cx, window, "view-data");
    change(cx, window, 0, 2, "for the old column");
    click(cx, window, "review-open");
    click(cx, window, "review-apply");
    says(cx, window, "review-error", STRUCTURE_RUNS);
    press(cx, window, "escape");
    table.run("COMMIT");
    settle_columns(cx, window, &["id", "status"]);
    assert_eq!(
        table.rows("status", "id"),
        [some(&["new one"]), some(&["new two"])]
    );
    assert_eq!(shown(cx, window, "pending-count"), "");

    // The tab is free again.
    change(cx, window, 0, 2, "for the new one");
    apply_rows(cx, window);
    assert_eq!(table.rows("status", "id")[0], some(&["for the new one"]));
}

/// The apply ends when the tab has the new columns, not with its last
/// statement. Another statement of the session holds the read back.
#[gpui_kit::test]
fn changes_to_rows_wait_until_the_tab_has_the_new_columns(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = statuses("wa_taken");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &table);
    let window = fixture.window;
    draft_the_swap(cx, window);
    start_structure(cx, window, &table);
    let session = session(cx, &fixture);
    krust_core::spawn(async move { session.execute("SELECT pg_sleep(3)").await });
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |_, _| {
        structure::describe(Store::Postgres, &table.name)
            .columns
            .len()
            == 2
    });
    view(cx, window, "view-data");
    change(cx, window, 0, 2, "for the old column");
    click(cx, window, "review-open");
    click(cx, window, "review-apply");
    says(cx, window, "review-error", STRUCTURE_RUNS);
    press(cx, window, "escape");
    settle_columns(cx, window, &["id", "status"]);
    assert_eq!(table.rows("status", "id")[0], some(&["new one"]));
}

#[gpui_kit::test]
fn a_structure_apply_waits_for_changes_to_rows(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_ddl");
    let window = fixture.window;
    change(cx, window, 0, 3, "first");
    change(cx, window, 1, 3, "second");
    click(cx, window, "review-open");
    click(cx, window, "review-transaction");
    table.run(HOLD_ROWS);
    click(cx, window, "review-apply");
    press(cx, window, "escape");
    view(cx, window, "view-structure");
    structure::edit(cx, window, 2, NAME, "remark");
    click(cx, window, "structure-review-open");
    structure::apply_review(cx, window);
    says(cx, window, "structure-review-error", ROWS_RUN);
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |_, _| {
        table.rows("note", "id")[1] == some(&["second"])
    });
    step(cx, window, |_, _| {});
    structure::apply_review(cx, window);
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
    });
    settle_columns(cx, window, &["id", "name", "remark", "qty"]);
    assert_eq!(shown(cx, window, "pending-count"), "");
}

/// The sidebar of another window renames the table under the apply.
#[gpui_kit::test]
fn a_rename_of_the_table_waits_for_an_apply_in_its_tab(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_side");
    let main = fixture.window;
    let renamed = format!("{}_b", table.name);
    let _drop = DropTable(Store::Postgres, renamed.clone());
    let path = format!("public.{}", table.name);
    menu(cx, main, tab_id(&path), "Move to new window");
    let second = popped_one(cx, &fixture).window;
    settle(cx, second, LIVE_WAIT, |window, _| {
        common::cell(window, 0, 1).is_some()
    });
    step(cx, second, |window, _| window.activate_window());
    change(cx, second, 0, 3, "kept");
    view(cx, second, "view-structure");
    structure::edit(cx, second, 2, NAME, "remark");
    start_structure(cx, second, &table);

    step(cx, main, |window, _| window.activate_window());
    structure::tree_menu(cx, main, format!("table:{path}"), "Rename table");
    step(cx, main, |window, cx| {
        window.click("structure-rename", cx);
        window.press("ctrl-a", cx);
        window.input(&renamed, cx);
    });
    click(cx, main, "structure-review-apply");
    says(cx, main, "structure-review-error", STRUCTURE_RUNS);
    table.run("COMMIT");
    settle_columns(cx, second, &["id", "name", "remark", "qty"]);

    // A review that is open there goes on with the new name.
    open_review_sql(cx, second);
    click(cx, main, "structure-review-apply");
    let tab = tab_id(&format!("public.{renamed}"));
    settle(cx, second, LIVE_WAIT, |window, _| {
        window.try_find(tab.clone()).is_some() && common::cell(window, 0, 3).is_some()
    });
    assert_eq!(shown(cx, second, cell_id(0, 3)), "kept");
    assert_eq!(shown(cx, second, "pending-count"), "1 change");
    let sql = shown(cx, second, "review-sql");
    assert!(
        sql.contains(&format!("UPDATE \"public\".\"{renamed}\"")),
        "{sql}"
    );
}

/// The table goes by another name for a moment when the tab reads it again:
/// a rename waits behind the apply in the same session, as from a SQL tab.
#[gpui_kit::test]
fn edits_follow_their_column_after_a_read_that_failed(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = statuses("wa_read");
    let _drop = DropTable(Store::Postgres, format!("{}_b", table.name));
    let away = structure::quoted(Store::Postgres, &_drop.1);
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &table);
    let window = fixture.window;
    change(cx, window, 0, 3, "kept");
    view(cx, window, "view-structure");
    structure::edit(cx, window, 2, NAME, "state");
    start_structure(cx, window, &table);
    let session = session(cx, &fixture);
    let name = structure::quoted(Store::Postgres, &table.name);
    let away_name = away.rsplit('.').next().unwrap().to_owned();
    let sql = format!("ALTER TABLE {name} RENAME TO {away_name}");
    let renaming = krust_core::spawn(async move { session.execute(&sql).await });
    table.run("COMMIT");
    common::block(async move { renaming.await.unwrap() }).unwrap();
    says(
        cx,
        window,
        "structure-error",
        "The table has no columns, or it no longer exists.",
    );
    let name = name.rsplit('.').next().unwrap().to_owned();
    table.run(&format!("ALTER TABLE {away} RENAME TO {name}"));

    // The rows still are in the old columns, so nothing is written before
    // the tab has the new ones.
    view(cx, window, "view-data");
    click(cx, window, "review-open");
    click(cx, window, "review-apply");
    says(cx, window, "review-error", NOT_READ);
    press(cx, window, "escape");
    settle_columns(cx, window, &["id", "status", "state"]);
    assert_eq!(shown(cx, window, "pending-count"), "1 change");
    apply_rows(cx, window);
    assert_eq!(table.rows("state", "id")[0], some(&["kept"]));
}

#[gpui_kit::test]
fn review_shows_the_sql_of_the_columns_as_they_are_now(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_sql");
    let window = fixture.window;
    change(cx, window, 0, 3, "kept");
    view(cx, window, "view-structure");
    structure::edit(cx, window, 2, NAME, "remark");
    start_structure(cx, window, &table);
    view(cx, window, "view-data");
    open_review_sql(cx, window);
    assert!(shown(cx, window, "review-sql").contains("SET \"note\""));
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, ("th", 3usize)) == "Sort by remark"
    });
    let sql = shown(cx, window, "review-sql");
    assert!(sql.contains("SET \"remark\""), "{sql}");
}

#[gpui_kit::test]
fn text_in_an_open_cell_is_named_when_its_column_goes(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_open");
    let window = fixture.window;
    view(cx, window, "view-structure");
    delete_column(cx, window, 2);
    start_structure(cx, window, &table);
    view(cx, window, "view-data");
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 3), cx)
    });
    step(cx, window, |window, cx| window.input("typed", cx));
    table.run("COMMIT");
    let gone = "Dropped the values of 1 pending change to a row in column note, which the table \
                no longer has.";
    // Data says it too: the user is there.
    says(cx, window, "grid-notice", gone);
    // The rows have the keyboard.
    press(cx, window, "ctrl-a");
    press(cx, window, "delete");
    assert_eq!(shown(cx, window, "pending-count"), "3 changes");
    view(cx, window, "view-structure");
    assert_eq!(shown(cx, window, "structure-error"), gone);
}

#[gpui_kit::test]
fn a_change_made_to_a_row_while_it_is_applied_stays(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_late");
    let window = fixture.window;
    change(cx, window, 0, 3, "sent");
    click(cx, window, "review-open");
    table.run(HOLD_ROWS);
    click(cx, window, "review-apply");
    press(cx, window, "escape");
    change(cx, window, 0, 3, "late");
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |_, _| {
        table.rows("note", "id")[0] == some(&["sent"])
    });
    let browser = cx.read(|cx| fixture.shell.read(cx).active_table_browser());
    let browser = browser.expect("the table's tab");
    settle(cx, window, LIVE_WAIT, |window, cx| {
        browser.read(cx).applying(cx).is_none() && common::cell(window, 0, 1).is_some()
    });
    assert_eq!(shown(cx, window, "pending-count"), "1 change");
    assert_eq!(shown(cx, window, cell_id(0, 3)), "late");
    apply_rows(cx, window);
    assert_eq!(table.rows("note", "id")[0], some(&["late"]));
}

#[gpui_kit::test]
fn text_typed_in_a_new_row_while_it_is_inserted_is_named(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_new");
    let window = fixture.window;
    click(cx, window, "add-row");
    for text in ["9", "new"] {
        step(cx, window, |window, cx| window.input(text, cx));
        press(cx, window, "tab");
    }
    press(cx, window, "escape");
    click(cx, window, "review-open");
    table.run(HOLD_ROWS);
    click(cx, window, "review-apply");
    press(cx, window, "escape");
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 3), cx)
    });
    step(cx, window, |window, cx| window.input("late", cx));
    table.run("COMMIT");
    says(
        cx,
        window,
        "grid-notice",
        "Dropped the changes made to 1 row while it was applied.",
    );
    assert_eq!(shown(cx, window, "pending-count"), "");
    // The rows have the keyboard.
    settle(cx, window, LIVE_WAIT, |window, _| {
        common::cell(window, 3, 1).as_deref() == Some("9")
    });
    press(cx, window, "ctrl-a");
    press(cx, window, "delete");
    assert_eq!(shown(cx, window, "pending-count"), "4 changes");
}

/// The user agreed to lose the change of one row, and makes another one in
/// the same column while the apply runs.
#[gpui_kit::test]
fn a_change_that_nobody_agreed_to_lose_is_named(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "wa_agreed");
    let window = fixture.window;
    change(cx, window, 0, 3, "agreed");
    view(cx, window, "view-structure");
    delete_column(cx, window, 2);
    click(cx, window, "structure-review-open");
    table.run(HOLD_DDL);
    structure::apply_review(cx, window);
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("discard-dialog").is_some()
    });
    click(cx, window, "discard-confirm");
    press(cx, window, "escape");
    settle_waiting(cx, window, &table);
    view(cx, window, "view-data");
    press(cx, window, "ctrl-z");
    change(cx, window, 1, 3, "late");
    assert_eq!(shown(cx, window, "pending-count"), "1 change");
    table.run("COMMIT");
    says(
        cx,
        window,
        "grid-notice",
        "Dropped the values of 1 pending change to a row in column note, which the table no \
         longer has.",
    );
}
