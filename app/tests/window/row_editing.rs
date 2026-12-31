//! Row editing and Review & apply against the dev Postgres and MariaDB in
//! `dev/compose.yaml`, driven through the real window. Every test here is
//! live: it runs when `KRUST_LIVE=1`. Each test works on a scratch table of
//! its own and drops it, so the seed tables stay as seeded. The `mariadb_`
//! tests run a check on MariaDB.

use crate::common;

use std::path::Path;

use crate::common::{LIVE_WAIT, Scratch, Store, cell, cell_id, label};
use gpui_kit::{AnyWindowHandle, AppContext as _, TestAppContext, test::TestWindowExt as _};

/// `id` that the server fills, `name text NOT NULL`, `note text`, `qty
/// integer NOT NULL DEFAULT 0`, with the rows (1, alpha, first, 1), (2,
/// beta, NULL, 2) and (3, gamma, third, 3).
fn items(store: Store, prefix: &str) -> Scratch {
    let id = match store {
        Store::Postgres => "id serial PRIMARY KEY",
        Store::MariaDb => "id int AUTO_INCREMENT PRIMARY KEY",
    };
    Scratch::create_in(
        store,
        prefix,
        &format!("{id}, name text NOT NULL, note text, qty integer NOT NULL DEFAULT 0"),
        "INSERT INTO {table} (name, note, qty) VALUES \
         ('alpha', 'first', 1), ('beta', NULL, 2), ('gamma', 'third', 3)",
    )
}

fn open(cx: &mut TestAppContext, dir: &Path, store: Store, table: &str) -> AnyWindowHandle {
    common::open_table_in(cx, dir, store, table, false)
}

/// Table columns of `items`; column 0 is the row number.
const ID: usize = 1;
const NAME: usize = 2;
const NOTE: usize = 3;
const QTY: usize = 4;

fn text(value: &str) -> Option<String> {
    Some(value.to_string())
}

/// Runs one step in the window, then lets the app settle, so events that a
/// step emits reach their subscribers before the next step.
fn step(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    act: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// Opens the inline editor on a cell, replaces its text, and presses Enter.
fn type_into(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
    value: &str,
) {
    step(cx, window, |window, cx| {
        window.double_click(cell_id(row, col), cx)
    });
    step(cx, window, |window, cx| {
        assert!(
            window.try_find("cell-editor").is_some(),
            "the editor opened"
        );
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(value, cx);
        window.press("enter", cx);
    });
}

fn changed(window: &mut gpui_kit::Window, row: usize, col: usize) -> bool {
    window
        .within(cell_id(row, col))
        .try_find("changed")
        .is_some()
}

fn has(window: &mut gpui_kit::Window, row: usize, col: usize, id: &'static str) -> bool {
    window.within(cell_id(row, col)).try_find(id).is_some()
}

/// Opens Review & apply, applies, and waits for the dialog to close.
fn review_and_apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| {
        assert!(window.try_find("review-dialog").is_some());
        window.click("review-apply", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
}

#[gpui_kit::test]
fn cell_edits_stage_null_and_empty_text_apart_then_apply(cx: &mut TestAppContext) {
    null_and_empty_text(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_cell_edits_stage_null_and_empty_text_apart_then_apply(cx: &mut TestAppContext) {
    null_and_empty_text(cx, Store::MariaDb);
}

fn null_and_empty_text(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p6_cells");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });

    // Escape leaves the cell as it was.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, NAME), cx)
    });
    step(cx, window, |window, cx| {
        window.input("zzz", cx);
        window.press("escape", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("cell-editor").is_none(),
            "Escape closes the editor"
        );
        assert_eq!(cell(window, 0, NAME).as_deref(), Some("alpha"));
        assert!(!changed(window, 0, NAME));
        assert!(window.try_find("pending-count").is_none());
    })
    .unwrap();

    // A NULL cell opened and closed with Enter stays NULL, not empty text.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(1, NOTE), cx)
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    cx.update_window(window, |_, window, _| {
        assert!(has(window, 1, NOTE, "null"));
        assert!(window.try_find("pending-count").is_none());
    })
    .unwrap();

    // Row 1: a new name, and NULL in its note through the editor's NULL.
    type_into(cx, window, 0, NAME, "alpha renamed");
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, NOTE), cx)
    });
    step(cx, window, |window, cx| window.click("cell-set-null", cx));
    // Row 3: its note becomes the empty string.
    type_into(cx, window, 2, NOTE, "");
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, NAME).as_deref(), Some("alpha renamed"));
        assert!(changed(window, 0, NAME));
        assert!(has(window, 0, NOTE, "null") && changed(window, 0, NOTE));
        assert_eq!(cell(window, 2, NOTE).as_deref(), Some(""));
        assert!(!has(window, 2, NOTE, "null") && changed(window, 2, NOTE));
        assert!(!changed(window, 1, NAME));
        assert_eq!(label(window, "pending-count"), "2 changes");
    })
    .unwrap();

    review_and_apply(cx, window);
    assert_eq!(
        scratch.rows("id, name, note", "id"),
        [
            [text("1"), text("alpha renamed"), None],
            [text("2"), text("beta"), None],
            [text("3"), text("gamma"), text("")],
        ]
    );
    // The grid reads the rows again, without markers.
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, NAME).as_deref() == Some("alpha renamed") && !changed(window, 0, NAME)
    });
}

/// Whether table row `row` carries the row marker `id`: `deleted` or
/// `draft`.
fn row_marked(window: &mut gpui_kit::Window, row: usize, id: &'static str) -> bool {
    has(window, row, 0, id)
}

/// Clicks the item labelled `label` in the open context menu.
fn menu_click(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) {
    step(cx, window, |window, cx| {
        let item = window.within("popup-menu").find_by_label(label);
        let id = item.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

/// Definition of done step 3: insert a row, update a cell, and delete a
/// row, then apply; a direct query shows the three changes.
#[gpui_kit::test]
fn an_insert_an_update_and_a_delete_apply_together(cx: &mut TestAppContext) {
    insert_update_delete(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_an_insert_an_update_and_a_delete_apply_together(cx: &mut TestAppContext) {
    insert_update_delete(cx, Store::MariaDb);
}

fn insert_update_delete(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p6_rows");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });

    // Update a cell of id 1.
    type_into(cx, window, 0, NAME, "alpha 2");
    // Delete id 2 with the Delete key.
    step(cx, window, |window, cx| window.click(cell_id(1, NAME), cx));
    step(cx, window, |window, cx| window.press("delete", cx));
    // Delete id 3 from its menu, then take the mark back with Delete.
    step(cx, window, |window, cx| {
        window.right_click(cell_id(2, NAME), cx)
    });
    menu_click(cx, window, "Delete row");
    cx.update_window(window, |_, window, _| {
        assert!(row_marked(window, 1, "deleted"));
        assert!(row_marked(window, 2, "deleted"));
    })
    .unwrap();
    step(cx, window, |window, cx| window.press("delete", cx));
    cx.update_window(window, |_, window, _| {
        assert!(row_marked(window, 1, "deleted"));
        assert!(
            !row_marked(window, 2, "deleted"),
            "Delete takes the mark back"
        );
    })
    .unwrap();

    // Add a row: it sits above the table's rows, and the editor opens on
    // `name`, the first column without a default.
    step(cx, window, |window, cx| window.click("add-row", cx));
    step(cx, window, |window, cx| {
        assert!(
            window
                .within(cell_id(0, NAME))
                .try_find("cell-editor")
                .is_some()
        );
        window.input("delta", cx);
        window.press("enter", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(row_marked(window, 0, "draft"));
        assert_eq!(cell(window, 0, 0).as_deref(), Some("new"));
        assert_eq!(cell(window, 0, NAME).as_deref(), Some("delta"));
        assert_eq!(cell(window, 0, ID).as_deref(), Some("auto"));
        assert_eq!(cell(window, 0, QTY).as_deref(), Some("DEFAULT"));
        // The table's rows moved down one; their numbers did not.
        assert_eq!(cell(window, 1, 0).as_deref(), Some("1"));
        assert_eq!(cell(window, 1, NAME).as_deref(), Some("alpha 2"));
        assert_eq!(label(window, "pending-count"), "3 changes");
    })
    .unwrap();

    // Sort by id, descending: the edits follow their rows by key.
    let header = ("th", ID);
    step(cx, window, |window, cx| window.click(header, cx));
    step(cx, window, |window, cx| window.click(header, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 1, ID).as_deref() == Some("3")
    });
    cx.update_window(window, |_, window, _| {
        assert!(row_marked(window, 0, "draft"), "new rows stay on top");
        assert_eq!(cell(window, 2, ID).as_deref(), Some("2"));
        assert!(row_marked(window, 2, "deleted"));
        assert_eq!(cell(window, 3, ID).as_deref(), Some("1"));
        assert_eq!(cell(window, 3, NAME).as_deref(), Some("alpha 2"));
        assert!(changed(window, 3, NAME));
        assert!(!row_marked(window, 1, "deleted") && !changed(window, 1, NAME));
    })
    .unwrap();

    step(cx, window, |window, cx| window.click("review-open", cx));
    cx.update_window(window, |_, window, _| {
        let changes: Vec<String> = (0..3usize)
            .map(|index| label(window, ("review-change", index)))
            .collect();
        assert_eq!(changes, ["Edit id = 1", "Delete id = 2", "Insert new row"]);
        assert_eq!(
            label(window, "review-sql-toggle"),
            "SQL that will run · 5 lines"
        );
        assert!(
            window.try_find("review-sql").is_none(),
            "the SQL starts collapsed"
        );
        assert!(
            window.try_find("review-confirm").is_none(),
            "not a Production connection"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });

    assert_eq!(
        scratch.rows("id, name, note, qty", "id"),
        [
            [text("1"), text("alpha 2"), text("first"), text("1")],
            [text("3"), text("gamma"), text("third"), text("3")],
            [text("4"), text("delta"), None, text("0")],
        ]
    );
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows" && cell(window, 0, ID).as_deref() == Some("4")
    });
}

#[gpui_kit::test]
fn a_failing_apply_rolls_back_and_keeps_the_pending_edits(cx: &mut TestAppContext) {
    failing_apply(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_failing_apply_rolls_back_and_keeps_the_pending_edits(cx: &mut TestAppContext) {
    failing_apply(cx, Store::MariaDb);
}

fn failing_apply(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p6_fail");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch.name);
    let (update, rejected) = match store {
        Store::Postgres => (
            r#"SET "qty" = $1 WHERE "id" = $2;  -- values: 'abc', '2'"#,
            "invalid input syntax for type integer",
        ),
        Store::MariaDb => (
            "SET `qty` = ? WHERE `id` = ?;  -- values: 'abc', '2'",
            "Incorrect integer value: 'abc'",
        ),
    };
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });
    type_into(cx, window, 0, NAME, "changed");
    // `qty` is an integer: the server rejects the text.
    type_into(cx, window, 1, QTY, "abc");

    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| {
        window.click("review-sql-toggle", cx)
    });
    cx.update_window(window, |_, window, _| {
        let sql = label(window, "review-sql");
        assert!(sql.starts_with("BEGIN;\nUPDATE "), "sql: {sql}");
        // The SQL binds the values; only the comment shows them.
        assert!(sql.contains(update), "sql: {sql}");
    })
    .unwrap();
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let error = label(window, "review-error");
        assert!(error.starts_with("Nothing was changed"), "error: {error}");
        assert!(error.contains(rejected), "error: {error}");
        assert_eq!(label(window, "pending-count"), "2 changes");
    })
    .unwrap();
    let seeded = [
        [text("1"), text("alpha"), text("1")],
        [text("2"), text("beta"), text("2")],
        [text("3"), text("gamma"), text("3")],
    ];
    assert_eq!(
        scratch.rows("id, name, qty", "id"),
        seeded,
        "the transaction rolled back"
    );

    // The preview stays open the next time the dialog opens.
    step(cx, window, |window, cx| window.click("review-cancel", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("review-dialog").is_none());
        assert!(
            changed(window, 0, NAME) && changed(window, 1, QTY),
            "the edits stay"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.click("review-open", cx));
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("review-sql").is_some(),
            "the preview remembers it was open"
        );
    })
    .unwrap();

    // One change at a time: the first applies, the second stops the run.
    step(cx, window, |window, cx| {
        window.click("review-transaction", cx)
    });
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "review-error").starts_with("Applied 1 of 2 changes")
    });
    assert_eq!(
        scratch.rows("id, name, qty", "id"),
        [
            [text("1"), text("changed"), text("1")],
            [text("2"), text("beta"), text("2")],
            [text("3"), text("gamma"), text("3")],
        ]
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "pending-count"), "1 change");
        assert_eq!(label(window, ("review-change", 0usize)), "Edit id = 2");
    })
    .unwrap();

    // Undo takes back the bad change and clears its error.
    step(cx, window, |window, cx| {
        window.click(("review-undo", 0usize), cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("review-error").is_none());
        assert!(window.try_find(("review-change", 0usize)).is_none());
        assert!(window.try_find("pending-count").is_none());
        assert_eq!(window.find("review-apply").disabled(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_change_whose_row_is_gone_stops_the_apply(cx: &mut TestAppContext) {
    row_gone(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_change_whose_row_is_gone_stops_the_apply(cx: &mut TestAppContext) {
    row_gone(cx, Store::MariaDb);
}

/// Another session deletes a row after the grid read it. The apply that
/// deletes it again matches no row, so it rolls back and names the row. An
/// update that writes the value the row already holds still counts its row.
fn row_gone(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "fix_gone");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });
    type_into(cx, window, 0, NOTE, "changed");
    step(cx, window, |window, cx| window.click(cell_id(1, NAME), cx));
    step(cx, window, |window, cx| window.press("delete", cx));
    type_into(cx, window, 2, NAME, "gamma 2");
    scratch.run("DELETE FROM {table} WHERE id = 2");
    scratch.run("UPDATE {table} SET name = 'gamma 2' WHERE id = 3");

    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "review-error"),
            "Nothing was changed: the transaction rolled back. \
             Row id = 2 no longer exists or was changed."
        );
        assert_eq!(label(window, ("review-change", 1usize)), "Delete id = 2");
        assert!(
            window
                .within(("review-change", 1usize))
                .try_find("review-missing")
                .is_some(),
            "the change that matched no row is marked"
        );
        assert!(
            window
                .within(("review-change", 0usize))
                .try_find("review-missing")
                .is_none()
        );
        assert_eq!(label(window, "pending-count"), "3 changes");
    })
    .unwrap();
    assert_eq!(
        scratch.rows("id, name, note", "id"),
        [
            [text("1"), text("alpha"), text("first")],
            [text("3"), text("gamma 2"), text("third")],
        ],
        "the update of id 1 rolled back"
    );

    // Without the delete, the rest applies. The update of id 3 writes the
    // name the row already has, and still counts as the row it matched.
    step(cx, window, |window, cx| {
        window.click(("review-undo", 1usize), cx)
    });
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
    assert_eq!(
        scratch.rows("id, name, note", "id"),
        [
            [text("1"), text("alpha"), text("changed")],
            [text("3"), text("gamma 2"), text("third")],
        ]
    );
}

/// Closing a tab, disconnecting, or closing the window asks before it drops
/// edits that wait for Review & apply.
#[gpui_kit::test]
fn closing_with_pending_edits_asks_first(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "fix_close");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch.name);
    let tab = format!("tab:public.{}", scratch.name);
    let close_tab = format!("tab-close:public.{}", scratch.name);
    let tree_item = format!("table:public.{}", scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });
    let asks = |cx: &mut TestAppContext, title: &str| {
        cx.update_window(window, |_, window, _| {
            assert_eq!(label(window, "discard-dialog"), title);
        })
        .unwrap();
        step(cx, window, |window, cx| window.click("discard-cancel", cx));
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find("discard-dialog").is_none());
            assert_eq!(label(window, "pending-count"), "1 change", "the edit stays");
        })
        .unwrap();
    };

    // Without edits, a tab closes at once.
    step(cx, window, |window, cx| window.click(close_tab.clone(), cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("discard-dialog").is_none());
        assert!(window.try_find(tab.clone()).is_none());
    })
    .unwrap();
    step(cx, window, |window, cx| window.click(tree_item.clone(), cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, NAME).as_deref() == Some("alpha")
    });

    type_into(cx, window, 0, NAME, "alpha 2");
    step(cx, window, |window, cx| window.click(close_tab.clone(), cx));
    asks(cx, &format!("Discard 1 change to {}?", scratch.name));
    step(cx, window, |window, cx| window.click("disconnect", cx));
    asks(cx, "Discard 1 change on local-dev?");
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    assert!(!visual.simulate_close(), "the window stays open");
    step(cx, window, |_, _| {});
    asks(cx, "Discard 1 change?");

    // "Discard and close" closes the tab and drops the edit.
    step(cx, window, |window, cx| window.click(close_tab.clone(), cx));
    step(cx, window, |window, cx| window.click("discard-confirm", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("discard-dialog").is_none());
        assert!(window.try_find(tab.clone()).is_none());
    })
    .unwrap();
    assert_eq!(scratch.rows("name", "id")[0], [text("alpha")]);

    // With nothing pending, the window may close at once.
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    assert!(visual.simulate_close());

    // With an edit, "Discard and close" closes the window.
    step(cx, window, |window, cx| window.click(tree_item.clone(), cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, NAME).as_deref() == Some("alpha")
    });
    type_into(cx, window, 0, NAME, "alpha 3");
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    assert!(!visual.simulate_close());
    step(cx, window, |_, _| {});
    cx.update_window(window, |_, window, cx| window.click("discard-confirm", cx))
        .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.windows().contains(&window),
        "Discard and close closes the window"
    );
    assert_eq!(scratch.rows("name", "id")[0], [text("alpha")]);
}

#[gpui_kit::test]
fn a_delete_on_a_production_connection_needs_the_tick(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "p6_prod");
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_on(cx, dir.path(), &scratch.name, true);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });
    step(cx, window, |window, cx| window.click(cell_id(0, NAME), cx));
    step(cx, window, |window, cx| window.press("delete", cx));
    step(cx, window, |window, cx| window.click("review-open", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("review-confirm").is_some());
        assert!(
            window
                .within("review-confirm")
                .try_find_by_label("Yes, delete 1 row on local-dev")
                .is_some()
        );
        assert_eq!(window.find("review-apply").disabled(), Some(true));
    })
    .unwrap();
    // Apply stays off.
    step(cx, window, |window, cx| window.click("review-apply", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("review-dialog").is_some());
    })
    .unwrap();
    assert_eq!(scratch.rows("id", "id").len(), 3);

    step(cx, window, |window, cx| {
        window.click("review-confirm-delete", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_ne!(window.find("review-apply").disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none()
    });
    assert_eq!(scratch.rows("id", "id"), [[text("2")], [text("3")]]);
}

#[gpui_kit::test]
fn a_table_without_a_primary_key_is_read_only(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = Scratch::create(
        "p6_nokey",
        "a integer, b text",
        "INSERT INTO {table} VALUES (1, 'one'), (2, 'two')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "2 rows"
    });
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx)
    });
    step(cx, window, |window, cx| {
        window.click(cell_id(0, 2), cx);
        window.press("delete", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("read-only").is_some());
        assert!(window.try_find("cell-editor").is_none());
        assert!(window.try_find("add-row").is_none());
        assert!(!row_marked(window, 0, "deleted"));
        assert!(window.try_find("pending-count").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn inline_editor_matches_grid_cell_text_size_and_padding(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "f15_grid");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });

    // Check a text cell (`alpha`, 5 chars -> 5 * 0.6 * 13 = 39.0 px in test metrics)
    // and an integer cell (`1`, 1 char -> 1 * 0.6 * 13 = 7.8 px).
    for (col, expected_text, replacement) in [(NAME, "alpha", "alpha edited"), (QTY, "1", "42")] {
        step(cx, window, |window, cx| {
            window.double_click(cell_id(0, col), cx)
        });
        cx.update_window(window, |_, window, cx| {
            let cell_bounds = window.find(cell_id(0, col)).bounds();
            let editor_bounds = window.find("cell-editor").bounds();
            let browser = fixture
                .shell
                .read(cx)
                .active_table_browser()
                .expect("table tab is active");
            let input = browser
                .read(cx)
                .active_inline_input(cx)
                .expect("grid inline editor is open");
            let state = input.read(cx);
            assert_eq!(state.value().as_ref(), expected_text);

            let text_bounds = state
                .range_to_bounds(&(0..expected_text.len()))
                .expect("editor text is laid out");
            let expected_width = gpui_kit::px(0.6 * 13.0 * expected_text.len() as f32);
            assert!(
                (text_bounds.size.width - expected_width).abs() < gpui_kit::px(0.1),
                "expected 13 px glyph width {expected_width:?} for {expected_text:?}, got {:?}",
                text_bounds.size.width
            );

            let left_inset = state
                .text_bounds()
                .expect("editor text bounds")
                .origin
                .x
                - cell_bounds.origin.x;
            assert!(
                (left_inset - gpui_kit::px(8.)).abs() < gpui_kit::px(0.5),
                "expected 8 px cell left inset (1 px border + 7 px pad), got {left_inset:?}"
            );

            let inner_height = editor_bounds.size.height - gpui_kit::px(2.);
            let input_height = window.find("cell-input").bounds().size.height;
            assert!(
                (input_height - inner_height).abs() < gpui_kit::px(0.5),
                "expected input height {inner_height:?} to fill editor interior, got {input_height:?}"
            );
        })
        .unwrap();

        step(cx, window, |window, cx| {
            window.press("ctrl-a", cx);
            window.press("backspace", cx);
            window.input(replacement, cx);
            window.press("enter", cx);
        });
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find("cell-editor").is_none());
            assert_eq!(cell(window, 0, col).as_deref(), Some(replacement));
            assert!(changed(window, 0, col));
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn review_dialog_sizes_from_window_filters_changes_and_highlights_sql(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let values = (1..=26)
        .map(|i| format!("('row_{i:02}', 'note_{i:02}', 'extra_{i:02}', 'detail_{i:02}')"))
        .collect::<Vec<_>>()
        .join(", ");
    let scratch = Scratch::create(
        "f16_review",
        "id serial PRIMARY KEY, \
         long_primary_description_column text NOT NULL, \
         long_secondary_description_column text, \
         long_tertiary_description_column text, \
         long_quaternary_description_column text",
        &format!(
            "INSERT INTO {{table}} (\
             long_primary_description_column, \
             long_secondary_description_column, \
             long_tertiary_description_column, \
             long_quaternary_description_column\
             ) VALUES {values}"
        ),
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "26 rows"
    });

    // Edit row 0 across three long-named columns so its UPDATE line is long
    // enough to soft-wrap inside the SQL preview editor.
    type_into(cx, window, 0, 2, "edited_alpha_value_for_wrap_check");
    type_into(cx, window, 0, 3, "edited_beta_value_for_wrap_check");
    type_into(cx, window, 0, 4, "edited_gamma_value_for_wrap_check");

    // Stage deletes on rows 1..24 (total = 24 pending changes).
    // Scroll back to the left edge first (editing col 4 may scroll horizontally),
    // then scroll down partway once we pass row 14 so bottom rows stay clear of
    // the horizontal scrollbar.
    step(cx, window, |window, cx| {
        window.scroll(
            "table",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(4000.), gpui_kit::px(0.))),
            cx,
        );
    });
    for row in 1..24usize {
        if row == 15 {
            step(cx, window, |window, cx| {
                window.scroll(
                    "table",
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                        gpui_kit::px(0.),
                        gpui_kit::px(-400.),
                    )),
                    cx,
                );
            });
        }
        step(cx, window, |window, cx| window.click(cell_id(row, 1), cx));
        step(cx, window, |window, cx| window.press("delete", cx));
        cx.update_window(window, |_, window, _| {
            assert!(
                row_marked(window, row, "deleted"),
                "row {row} should be marked deleted"
            );
        })
        .unwrap();
    }

    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "pending-count"), "24 changes");
    })
    .unwrap();

    step(cx, window, |window, cx| window.click("review-open", cx));
    // Collapse SQL if a prior test left it open so we measure the full list height.
    step(cx, window, |window, cx| {
        if window.try_find("review-sql").is_some() {
            window.click("review-sql-toggle", cx);
        }
    });

    cx.update_window(window, |_, window, _| {
        let dialog_bounds = window.find("review-dialog").bounds();
        let list_bounds = window.find("review-changes").bounds();
        let apply_bounds = window.find("review-apply").bounds();
        assert!(
            dialog_bounds.size.width > gpui_kit::px(740.),
            "dialog should widen past fixed 740 px, got {:?}",
            dialog_bounds.size.width
        );
        assert!(
            list_bounds.size.height > gpui_kit::px(280.),
            "change list should grow past fixed 280 px, got {:?}",
            list_bounds.size.height
        );
        assert!(
            apply_bounds.bottom() <= window.viewport_size().height,
            "Apply button must remain inside viewport: {:?} vs {:?}",
            apply_bounds.bottom(),
            window.viewport_size().height
        );
        let fully_visible = (0..24usize)
            .filter(|&i| {
                window.try_find(("review-change", i)).is_some_and(|card| {
                    let b = card.bounds();
                    b.top() >= list_bounds.top() && b.bottom() <= list_bounds.bottom()
                })
            })
            .count();
        assert!(
            fully_visible > 4,
            "expected more than 4 cards visible without scrolling, got {fully_visible} \
             (list height {:?})",
            list_bounds.size.height
        );
    })
    .unwrap();

    // Search narrows the 24 changes to row 17, keeping its original index for Undo.
    step(cx, window, |window, cx| {
        window.click("review-search", cx);
        window.input("id = 17", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "review-search-count"), "1 of 24");
        assert!(window.try_find(("review-change", 16usize)).is_some());
        assert_eq!(label(window, ("review-change", 16usize)), "Delete id = 17");
        assert!(window.try_find(("review-change", 0usize)).is_none());
        assert!(window.try_find(("review-change", 1usize)).is_none());
    })
    .unwrap();

    // Undo on the filtered card removes that exact change.
    step(cx, window, |window, cx| {
        window.click(("review-undo", 16usize), cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "pending-count"), "23 changes");
        assert_eq!(label(window, "review-search-count"), "0 of 23");
        assert!(window.try_find(("review-change", 16usize)).is_none());
    })
    .unwrap();

    // Clear search: the remaining 23 changes reappear.
    step(cx, window, |window, cx| {
        window.click("review-search", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("review-search-count").is_none());
        assert!(window.try_find(("review-change", 0usize)).is_some());
        assert!(window.try_find(("review-change", 22usize)).is_some());
        assert!(window.try_find(("review-change", 23usize)).is_none());
    })
    .unwrap();

    // Expand SQL preview: verify it uses a read-only SQL-highlighted Editor with soft wrap.
    step(cx, window, |window, cx| {
        window.click("review-sql-toggle", cx);
    });
    let expected_sql = cx
        .update_window(window, |_, window, cx| {
            let expected = label(window, "review-sql");
            assert!(expected.contains("UPDATE "));
            let editor_el = window
                .within("review-sql")
                .try_find("input-state")
                .expect("SQL preview must render an Editor, not plain divs");
            assert_eq!(editor_el.role(), Some(gpui_kit::Role::MultilineTextInput));
            assert_eq!(editor_el.value(), Some(expected.as_str()));

            let browser = fixture
                .shell
                .read(cx)
                .active_table_browser()
                .expect("table tab is active");
            let sql_editor = browser
                .read(cx)
                .active_review_sql_editor(cx)
                .expect("review SQL editor is active");
            let state = sql_editor.read(cx);
            assert_eq!(state.language_name(), "sql");
            assert!(
                state.line_number_width() <= gpui_kit::px(8.),
                "expected no line-number gutter, got {:?}",
                state.line_number_width()
            );
            assert!(
                state.display_map().wrap_row_count() > expected.lines().count(),
                "long UPDATE statement should soft-wrap inside the SQL preview editor"
            );
            expected
        })
        .unwrap();

    // Typing into the read-only SQL preview leaves its text unchanged.
    step(cx, window, |window, cx| {
        window.within("review-sql").click("input-state", cx);
        window.input("ZZZ", cx);
    });
    cx.update_window(window, |_, window, _| {
        let editor_el = window.within("review-sql").find("input-state");
        assert_eq!(editor_el.value(), Some(expected_sql.as_str()));
    })
    .unwrap();
}

#[gpui_kit::test]
fn grid_shortcuts_step_cells_set_null_duplicate_and_apply_review(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "grid_shortcuts");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch.name);
    let set_null_key = if cfg!(target_os = "macos") {
        "cmd-shift-backspace"
    } else {
        "ctrl-shift-backspace"
    };
    let use_default_key = if cfg!(target_os = "macos") {
        "cmd-alt-backspace"
    } else {
        "ctrl-alt-backspace"
    };
    let duplicate_key = if cfg!(target_os = "macos") {
        "cmd-shift-d"
    } else {
        "ctrl-shift-d"
    };
    let review_key = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    let apply_key = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };

    // Double-click row 0 NAME, type "stepped", press Tab to move to NOTE,
    // type "tabbed", press Shift+Tab to step back to NAME and confirm commit.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, NAME), cx);
    });
    step(cx, window, |window, cx| window.input("stepped", cx));
    step(cx, window, |window, cx| window.press("tab", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, NAME), text("stepped"));
        assert!(
            window.try_find("cell-editor").is_some(),
            "Tab should keep inline editing open on the next cell"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.input("tabbed", cx));
    step(cx, window, |window, cx| window.press("shift-tab", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, NOTE), text("tabbed"));
        assert!(
            window.try_find("cell-editor").is_some(),
            "Shift+Tab should keep inline editing open on the previous cell"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.press("escape", cx));

    // Set NULL via shortcut on selected nullable cell (row 2, NOTE "third").
    step(cx, window, |window, cx| {
        window.click(cell_id(2, NOTE), cx);
        window.press(set_null_key, cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 2, NOTE), text("NULL"));
    })
    .unwrap();

    // Duplicate row 0 via shortcut: creates a draft row above with copied values, its id left to the server.
    step(cx, window, |window, cx| {
        window.click(cell_id(0, NAME), cx);
        window.press(duplicate_key, cx);
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    cx.update_window(window, |_, window, _| {
        // Draft row sits at index 0: id is the server's, name/note/qty copied from row 0.
        assert_eq!(cell(window, 0, ID), text("auto"));
        assert_eq!(cell(window, 0, NAME), text("stepped"));
        assert_eq!(cell(window, 0, NOTE), text("tabbed"));
        assert_eq!(cell(window, 0, QTY), text("1"));
    })
    .unwrap();

    // Use default via shortcut on the draft row's qty cell (defaults to 0).
    step(cx, window, |window, cx| {
        window.click(cell_id(0, QTY), cx);
        window.press(use_default_key, cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, QTY), text("DEFAULT"));
    })
    .unwrap();

    // Open Review with Ctrl/Cmd+S, then apply with Ctrl/Cmd+Enter.
    step(cx, window, |window, cx| window.press(review_key, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_some()
    });
    step(cx, window, |window, cx| window.press(apply_key, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });

    // Verify all 3 changes landed in Postgres.
    assert_eq!(
        scratch.rows("id, name, note, qty", "id"),
        [
            [text("1"), text("stepped"), text("tabbed"), text("1")],
            [text("2"), text("beta"), None, text("2")],
            [text("3"), text("gamma"), None, text("3")],
            [text("4"), text("stepped"), text("tabbed"), text("0")],
        ]
    );
}

/// F17: undo and redo take one user action at a time, from the keys and from
/// the buttons, and stop at an apply.
#[gpui_kit::test]
fn undo_and_redo_step_through_edits_deletes_and_new_rows(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    let scratch = items(Store::Postgres, "f17_undo");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("undo-step").is_none(),
            "nothing to undo yet"
        );
    })
    .unwrap();

    // Three steps: an edit, a delete, a new row with one value.
    type_into(cx, window, 0, NAME, "ALPHA");
    step(cx, window, |window, cx| {
        window.click(cell_id(1, NAME), cx);
        window.press("delete", cx);
    });
    step(cx, window, |window, cx| window.click("add-row", cx));
    step(cx, window, |window, cx| {
        window.input("delta", cx);
        window.press("enter", cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "pending-count"), "3 changes");
        assert_eq!(label(window, "undo-step"), "Undo edit name");
        assert_eq!(label(window, "redo-step"), "Nothing to redo");
        assert_eq!(cell(window, 0, NAME), text("delta"));
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(cell(window, 0, NAME), text("DEFAULT"));
        assert_eq!(label(window, "undo-step"), "Undo add row");
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(cell(window, 0, NAME), text("ALPHA"));
        assert!(row_marked(window, 1, "deleted"));
        assert_eq!(label(window, "undo-step"), "Undo delete row");
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert!(!row_marked(window, 1, "deleted"));
        assert_eq!(label(window, "pending-count"), "1 change");
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(cell(window, 0, NAME), text("alpha"));
        assert!(window.try_find("pending-count").is_none());
        // Everything is undone, so only Redo has a step.
        assert_eq!(label(window, "undo-step"), "Nothing to undo");
        assert_eq!(label(window, "redo-step"), "Redo edit name");
        window.press(redo, cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(cell(window, 0, NAME), text("ALPHA"));
        window.click("redo-step", cx);
    });
    step(cx, window, |window, cx| {
        assert!(row_marked(window, 1, "deleted"));
        window.click("discard-edits", cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(cell(window, 0, NAME), text("alpha"));
        assert_eq!(label(window, "undo-step"), "Undo discard 2 changes");
        window.click("undo-step", cx);
    });
    // The button writes what an open editor holds first, and takes that back.
    step(cx, window, |window, cx| {
        assert_eq!(cell(window, 0, NAME), text("ALPHA"));
        assert!(row_marked(window, 1, "deleted"));
        window.double_click(cell_id(2, NAME), cx)
    });
    step(cx, window, |window, cx| window.input("typed", cx));
    step(cx, window, |window, cx| window.click("undo-step", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("cell-editor").is_none());
        assert_eq!(cell(window, 2, NAME), text("gamma"));
        assert_eq!(label(window, "redo-step"), "Redo edit name");
    })
    .unwrap();

    // An applied change is in the table: undo has nothing to take back.
    review_and_apply(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, NAME) == text("ALPHA")
    });
    step(cx, window, |window, cx| {
        assert!(window.try_find("undo-step").is_none());
        window.click(cell_id(0, NAME), cx);
        window.press(undo, cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, NAME), text("ALPHA"));
        assert!(window.try_find("pending-count").is_none());
    })
    .unwrap();
    assert_eq!(
        scratch.rows("id, name", "id"),
        [[text("1"), text("ALPHA")], [text("3"), text("gamma")]]
    );
}
