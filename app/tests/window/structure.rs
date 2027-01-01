//! Table structure editing (`P11`): the Structure view of a table tab,
//! driven through the real window against the dev Postgres and MariaDB in
//! `dev/compose.yaml`. Every test here is live: it runs when `KRUST_LIVE=1`.
//! Each test works on scratch tables of its own and drops them, so the seed
//! tables stay as seeded.

use std::path::Path;

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, ScrollDelta, SharedString, TestAppContext,
    Window, point, px, test::TestWindowExt as _,
};
use krust_core::sql::{Dialect, TableRef};

use crate::common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell_id, label};

/// Runs one step in the window, then lets the app settle, so events that a
/// step emits reach their subscribers before the next step.
pub fn step(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    act: impl FnOnce(&mut Window, &mut App),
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

/// Right-clicks `target` inside `scope`, then clicks the menu item
/// labelled `item`.
pub fn menu(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    scope: &'static str,
    target: impl Into<ElementId>,
    item: &str,
) {
    let target = target.into();
    step(cx, window, |window, cx| {
        window.within(scope).right_click(target, cx)
    });
    step(cx, window, |window, cx| {
        let found = window.within("popup-menu").find_by_label(item);
        let id = found.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

/// The text of a cell of the list inside `scope`, when it is on screen.
pub fn cell_in(window: &mut Window, scope: &'static str, row: usize, col: usize) -> Option<String> {
    window
        .within(scope)
        .try_find(cell_id(row, col))
        .and_then(|cell| cell.label().map(str::to_owned))
}

/// The texts of column `col` of the list inside `scope`, top to bottom.
pub fn column_in(window: &mut Window, scope: &'static str, col: usize) -> Vec<String> {
    (0..)
        .map_while(|row| cell_in(window, scope, row, col))
        .collect()
}

pub fn dialect(store: Store) -> Dialect {
    match store {
        Store::Postgres => Dialect::Postgres,
        Store::MariaDb => Dialect::MariaDb,
    }
}

pub fn quoted(store: Store, name: &str) -> String {
    dialect(store).quote_table(&TableRef::new(store.schema(), name))
}

/// A parent table `id`, `label`, and a child that points at it: `id`,
/// `parent_id` (a key with `ON DELETE CASCADE`), `code` (indexed, with a
/// comment), and `note`.
fn parent_and_child(store: Store, prefix: &str) -> (Scratch, Scratch) {
    let parent = Scratch::create_in(
        store,
        &format!("{prefix}_parent"),
        "id integer PRIMARY KEY, label varchar(40)",
        "INSERT INTO {table} (id, label) VALUES (1, 'one')",
    );
    let comment = match store {
        Store::Postgres => "",
        Store::MariaDb => " COMMENT 'Shown to support'",
    };
    let child = Scratch::create_in(
        store,
        &format!("{prefix}_child"),
        &format!(
            "id integer PRIMARY KEY, \
             parent_id integer REFERENCES {}(id) ON DELETE CASCADE, \
             code varchar(16){comment}, note text",
            quoted(store, &parent.name)
        ),
        match store {
            Store::Postgres => "CREATE INDEX ON {table} (code)",
            Store::MariaDb => "CREATE INDEX code_idx ON {table} (code)",
        },
    );
    if store == Store::Postgres {
        child.run("COMMENT ON COLUMN {table}.code IS 'Shown to support'");
    }
    // The tab opens on Data, which waits for a row.
    child.run("INSERT INTO {table} (id, parent_id, code, note) VALUES (1, 1, 'A', 'first')");
    (parent, child)
}

/// Opens `table` and switches its tab to Structure.
pub fn open_structure(
    cx: &mut TestAppContext,
    dir: &Path,
    store: Store,
    table: &str,
    production: bool,
) -> Fixture {
    let fixture = common::open_table_fixture(cx, dir, store, table, production);
    let window = fixture.window;
    step(cx, window, |window, cx| window.click("view-structure", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell_in(window, "structure-columns", 0, 0).is_some()
            && !label(window, "section-used-by").ends_with('…')
    });
    fixture
}

pub fn section_label(window: &mut Window, section: &'static str) -> String {
    label(window, section)
}

#[gpui_kit::test]
fn structure_lists_columns_keys_and_who_points_here(cx: &mut TestAppContext) {
    lists_columns_keys_and_who_points_here(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_structure_lists_columns_keys_and_who_points_here(cx: &mut TestAppContext) {
    lists_columns_keys_and_who_points_here(cx, Store::MariaDb);
}

fn lists_columns_keys_and_who_points_here(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let (parent, child) = parent_and_child(store, "p11b_read");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &child.name, false);
    let window = fixture.window;

    // The left menu counts each section. MariaDB keeps an index for the key.
    let indexes = match store {
        Store::Postgres => 2,
        Store::MariaDb => 3,
    };
    cx.update_window(window, |_, window, _| {
        assert_eq!(section_label(window, "section-columns"), "Columns 4");
        assert_eq!(
            section_label(window, "section-indexes"),
            format!("Indexes {indexes}")
        );
        assert_eq!(
            section_label(window, "section-foreign-keys"),
            "Foreign keys 1"
        );
        assert_eq!(section_label(window, "section-used-by"), "Referenced by 0");
        assert_eq!(
            column_in(window, "structure-columns", 0),
            ["id", "parent_id", "code", "note"]
        );
        assert_eq!(
            column_in(window, "structure-columns", KEY),
            [
                "PRIMARY KEY",
                // InnoDB keeps an index for a foreign key.
                match store {
                    Store::Postgres => "",
                    Store::MariaDb => "INDEX",
                },
                "INDEX",
                ""
            ]
        );
        assert_eq!(
            column_in(window, "structure-columns", FOREIGN_KEY),
            ["", &format!("{}.id CASCADE", parent.name), "", ""]
        );
        assert_eq!(
            cell_in(window, "structure-columns", 2, COMMENT).as_deref(),
            Some("Shown to support")
        );
        assert_eq!(
            column_in(window, "structure-columns", 2),
            ["No", "Yes", "Yes", "Yes"]
        );
    })
    .unwrap();

    // One filter box narrows the open section; "Keys only" keeps key columns.
    step(cx, window, |window, cx| {
        window.click("structure-filter", cx);
        window.input("par", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(column_in(window, "structure-columns", 0), ["parent_id"]);
        assert_eq!(label(window, "structure-filter-count"), "1 of 4");
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.click("structure-keys-only", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            column_in(window, "structure-columns", 0),
            ["id", "parent_id", "code"]
        );
    })
    .unwrap();

    // Foreign keys: database SQL terms, and Open shows the other table.
    step(cx, window, |window, cx| {
        window.click("section-foreign-keys", cx)
    });
    let on_update = match store {
        Store::Postgres => "NO ACTION",
        Store::MariaDb => "RESTRICT",
    };
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-points-to", 0, 0).as_deref(),
            Some("parent_id")
        );
        assert_eq!(
            cell_in(window, "structure-points-to", 0, 2),
            Some(format!("{} . id", parent.name))
        );
        assert_eq!(
            cell_in(window, "structure-points-to", 0, 3).as_deref(),
            Some("CASCADE")
        );
        assert_eq!(
            cell_in(window, "structure-points-to", 0, 4).as_deref(),
            Some(on_update)
        );
    })
    .unwrap();
    let open = format!("Open {}", parent.name);
    menu(cx, window, "structure-points-to", cell_id(0, 0), &open);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "section-used-by") == "Referenced by 1"
    });
    let shown = cx.read(|cx| fixture.shell.read(cx).breadcrumb(cx));
    assert_eq!(
        shown.last(),
        Some(&SharedString::from(format!(
            "{}.{}",
            store.schema(),
            parent.name
        )))
    );
    step(cx, window, |window, cx| window.click("section-used-by", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-used-by", 0, 0),
            Some(format!("{} . parent_id", child.name))
        );
        assert_eq!(
            cell_in(window, "structure-used-by", 0, 3).as_deref(),
            Some("CASCADE")
        );
    })
    .unwrap();
}

/// `id`, `name varchar(40) NOT NULL`, `note text`, `qty integer DEFAULT 0`,
/// with one row.
pub fn items(store: Store, prefix: &str) -> Scratch {
    Scratch::create_in(
        store,
        prefix,
        "id integer PRIMARY KEY, name varchar(40) NOT NULL, note text, qty integer DEFAULT 0",
        "INSERT INTO {table} (id, name, note, qty) VALUES (1, 'alpha', 'first', 1)",
    )
}

/// The row of column `name` in the Columns list.
pub fn row_of(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) -> usize {
    cx.update_window(window, |_, window, _| {
        column_in(window, "structure-columns", 0)
            .iter()
            .position(|shown| shown == name)
            .unwrap_or_else(|| panic!("no column {name}"))
    })
    .unwrap()
}

/// Replaces what the open inline editor holds with `text` and presses Enter.
pub fn type_and_enter(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    step(cx, window, |window, cx| {
        assert!(
            window.try_find("structure-editor").is_some(),
            "the editor opened"
        );
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(text, cx);
        window.press("enter", cx);
    });
}

/// Clicks a cell of the Columns list, which opens its popover.
pub fn open_cell(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) {
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .click(cell_id(row, col), cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-popover").is_some()
    });
}

/// Edits a cell of the Columns list: Type and Default in their popover, and
/// Name and Comment in place after a double click. The Comment column sits
/// past the test window's right edge, so the list scrolls there and back.
pub fn edit(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize, text: &str) {
    if col == TYPE || col == DEFAULT {
        open_cell(cx, window, row, col);
        step(cx, window, |window, cx| {
            window.input(text, cx);
            window.press("enter", cx);
        });
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find("structure-popover").is_none());
        })
        .unwrap();
        return;
    }
    let far = col == COMMENT;
    if far {
        step(cx, window, |window, cx| {
            let right = ScrollDelta::Pixels(point(px(-4000.), px(0.)));
            window
                .within("structure-columns")
                .scroll(cell_id(row, NAME), right, cx);
        });
    }
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .double_click(cell_id(row, col), cx)
    });
    type_and_enter(cx, window, text);
    if far {
        step(cx, window, |window, cx| {
            let left = ScrollDelta::Pixels(point(px(4000.), px(0.)));
            window
                .within("structure-columns")
                .scroll(cell_id(row, col), left, cx);
        });
    }
}

/// Clicks Apply in Review SQL once it can apply: the server has said how
/// the type changes convert.
pub fn apply_review(cx: &mut TestAppContext, window: AnyWindowHandle) {
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.find("structure-review-apply").disabled() != Some(true)
    });
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
}

pub fn review_cards(window: &mut Window) -> Vec<String> {
    (0..)
        .map_while(|index| {
            window
                .try_find(ElementId::from(("structure-review-card", index as usize)))
                .and_then(|card| card.label().map(str::to_owned))
        })
        .collect()
}

/// The table's columns as the server reads them now.
pub fn describe(store: Store, table: &str) -> krust_core::sql::TableDetails {
    let driver = store.driver();
    let table = TableRef::new(store.schema(), table);
    common::block(async move { driver.describe(&table).await }).unwrap()
}

pub const NAME: usize = 0;
pub const TYPE: usize = 1;
pub const NULLABLE: usize = 2;
pub const DEFAULT: usize = 3;
pub const KEY: usize = 4;
pub const FOREIGN_KEY: usize = 5;
pub const COMMENT: usize = 6;

#[gpui_kit::test]
fn column_drafts_review_undo_and_apply(cx: &mut TestAppContext) {
    column_drafts(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_column_drafts_review_undo_and_apply(cx: &mut TestAppContext) {
    column_drafts(cx, Store::MariaDb);
}

fn column_drafts(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p11b_cols");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;

    // Add column opens the new column's name; its type and default follow.
    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    type_and_enter(cx, window, "tier");
    let tier = row_of(cx, window, "tier");
    edit(cx, window, tier, TYPE, "varchar(20)");
    edit(cx, window, tier, DEFAULT, "'gold'");

    // Edit a column in place: name, type, can be empty, default.
    let note = row_of(cx, window, "note");
    edit(cx, window, note, NAME, "remark");
    edit(cx, window, note, TYPE, "varchar(200)");
    edit(cx, window, note, DEFAULT, "'none yet'");
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .double_click(cell_id(note, NULLABLE), cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", note, NAME).as_deref(),
            Some("remark")
        );
        assert_eq!(
            cell_in(window, "structure-columns", note, NULLABLE).as_deref(),
            Some("No")
        );
        assert_eq!(
            cell_in(window, "structure-columns", tier, DEFAULT).as_deref(),
            Some("'gold'")
        );
    })
    .unwrap();

    // Delete a column from its menu; a comment change waits as a fourth.
    let qty = row_of(cx, window, "qty");
    menu(
        cx,
        window,
        "structure-columns",
        cell_id(qty, NAME),
        "Delete column",
    );
    let name = row_of(cx, window, "name");
    edit(cx, window, name, COMMENT, "Shown on the label");
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-pending"), "4 changes");
    })
    .unwrap();

    // Review SQL: one card per change in the order they run, the SQL, and
    // Undo takes one back.
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    step(cx, window, |window, cx| {
        assert_eq!(
            review_cards(window),
            [
                "Delete column qty",
                "Change column note",
                "Change column name",
                "Add column tier"
            ]
        );
        if window.try_find("structure-review-sql").is_none() {
            window.click("structure-review-sql-toggle", cx);
        }
    });
    let quote = |name: &str| dialect(store).quote_ident(name);
    cx.update_window(window, |_, window, _| {
        let sql = label(window, "structure-review-sql");
        assert!(
            sql.contains(&format!("DROP COLUMN {}", quote("qty"))),
            "{sql}"
        );
        assert!(sql.contains("'gold'"), "{sql}");
        assert!(sql.contains("'Shown on the label'"), "{sql}");
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click(ElementId::from(("structure-review-undo", 2usize)), cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            ["Delete column qty", "Change column note", "Add column tier"]
        );
        assert_eq!(label(window, "structure-pending"), "3 changes");
        assert!(
            !label(window, "structure-review-sql").contains("Shown on the label"),
            "the undone change left the SQL"
        );
    })
    .unwrap();

    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
            && column_in(window, "structure-columns", 0) == ["id", "name", "remark", "tier"]
    });

    let details = describe(store, &scratch.name);
    let names: Vec<&str> = details
        .columns
        .iter()
        .map(|info| info.column.name.as_str())
        .collect();
    assert_eq!(names, ["id", "name", "remark", "tier"]);
    let remark = &details.columns[2];
    assert!(!remark.nullable);
    assert!(
        remark.column.db_type.contains("varchar(200)")
            || remark.column.db_type == "character varying(200)",
        "{}",
        remark.column.db_type
    );
    assert_eq!(
        details.columns[1].comment, None,
        "the undone comment did not run"
    );
    assert_eq!(
        scratch.rows("remark, tier", "id"),
        [[Some("first".to_string()), Some("gold".to_string())]]
    );

    // The Data view reads the new columns.
    step(cx, window, |window, cx| window.click("view-data", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        common::cell(window, 0, 4).as_deref() == Some("gold")
    });
}

/// Opens quick open with its key, which works only while krust has the
/// keyboard.
fn quick_open(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.press("ctrl-p", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("quick-open-input").is_some()
    });
}

fn close_quick_open(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.press("escape", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none()
    });
}

#[gpui_kit::test]
fn the_keyboard_follows_the_data_and_structure_switch(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let table = Scratch::create(
        "switch",
        "id integer PRIMARY KEY, switch_note text",
        "INSERT INTO {table} VALUES (1, 'first')",
    );
    let window = open_structure(cx, dir.path(), Store::Postgres, &table.name, false).window;
    let data = |window: &Window| common::cell(window, 0, 2).as_deref() == Some("first");

    // Each switch takes the list that has the keyboard off the screen.
    step(cx, window, |window, cx| {
        window.within("structure-columns").click(cell_id(0, 0), cx)
    });
    step(cx, window, |window, cx| window.click("view-data", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| data(window));
    quick_open(cx, window);
    close_quick_open(cx, window);
    step(cx, window, |window, cx| window.click(cell_id(0, 2), cx));
    step(cx, window, |window, cx| window.click("view-structure", cx));
    quick_open(cx, window);

    // So does a jump from quick open to a column in Data.
    let row = ElementId::from(SharedString::from(format!(
        "quick-open-row:column:c-local-dev:public.{}:switch_note",
        table.name
    )));
    step(cx, window, |window, cx| window.input("switch_note", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(row.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(row.clone(), cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none() && data(window)
    });
    quick_open(cx, window);
}

#[gpui_kit::test]
fn a_failed_postgres_apply_changes_nothing(cx: &mut TestAppContext) {
    failed_apply(cx, Store::Postgres);
}

#[gpui_kit::test]
fn a_failed_mariadb_apply_says_which_changes_ran(cx: &mut TestAppContext) {
    failed_apply(cx, Store::MariaDb);
}

/// Deletes `note`, gives `name` a type the server does not know, and adds
/// a column. The delete runs first, then the type change fails.
fn failed_apply(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p11b_fail");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;
    let note = row_of(cx, window, "note");
    menu(
        cx,
        window,
        "structure-columns",
        cell_id(note, NAME),
        "Delete column",
    );
    let name = row_of(cx, window, "name");
    edit(cx, window, name, TYPE, "no_such_type");
    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    type_and_enter(cx, window, "extra");
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    step(cx, window, |window, _| {
        assert_eq!(
            review_cards(window),
            [
                "Delete column note",
                "Change column name",
                "Add column extra"
            ]
        );
        if store == Store::MariaDb {
            assert!(window.try_find("structure-review-one-at-a-time").is_some());
            assert!(window.try_find("structure-review-transaction").is_none());
        } else {
            assert!(window.try_find("structure-review-transaction").is_some());
        }
    });
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review-error").is_some()
    });
    let names = |store| -> Vec<String> {
        describe(store, &scratch.name)
            .columns
            .into_iter()
            .map(|info| info.column.name)
            .collect()
    };
    match store {
        Store::Postgres => {
            cx.update_window(window, |_, window, _| {
                let error = label(window, "structure-review-error");
                assert!(
                    error.starts_with("Nothing was changed: the transaction rolled back."),
                    "{error}"
                );
                assert_eq!(review_cards(window).len(), 3, "every card stays");
            })
            .unwrap();
            assert_eq!(names(store), ["id", "name", "note", "qty"]);
        }
        Store::MariaDb => {
            common::settle(cx, window, LIVE_WAIT, |window, _| {
                review_cards(window) == ["Change column name", "Add column extra"]
            });
            cx.update_window(window, |_, window, _| {
                let error = label(window, "structure-review-error");
                assert!(
                    error.starts_with("Applied 1 of 3 changes, then stopped."),
                    "{error}"
                );
                assert_eq!(label(window, "structure-pending"), "2 changes");
            })
            .unwrap();
            assert_eq!(names(store), ["id", "name", "qty"]);
        }
    }
}

/// Postgres converts text to a number only with a cast: Review SQL says the
/// values are converted, a value that is not a number rolls the change back
/// with the server's message, and once it is fixed every value converts.
#[gpui_kit::test]
fn a_text_column_becomes_a_number_or_nothing_changes(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let scratch = Scratch::create_in(
        store,
        "p11c_qty",
        "id integer PRIMARY KEY, qty text",
        "INSERT INTO {table} (id, qty) VALUES (1, '12'), (2, 'x2')",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;
    let qty = row_of(cx, window, "qty");
    edit(cx, window, qty, TYPE, "integer");
    let converts = ElementId::from(("structure-review-converts", 0usize));
    let review = |cx: &mut TestAppContext| {
        step(cx, window, |window, cx| {
            window.click("structure-review-open", cx)
        });
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find(converts.clone()).is_some()
        });
    };
    review(cx);
    step(cx, window, |window, cx| {
        assert_eq!(review_cards(window), ["Change column qty"]);
        assert_eq!(
            label(window, converts.clone()),
            "Existing values are converted to integer"
        );
        if window.try_find("structure-review-sql").is_none() {
            window.click("structure-review-sql-toggle", cx);
        }
    });
    cx.update_window(window, |_, window, _| {
        let sql = label(window, "structure-review-sql");
        assert!(
            sql.contains("ALTER COLUMN \"qty\" TYPE integer USING \"qty\"::integer"),
            "{sql}"
        );
    })
    .unwrap();
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let error = label(window, "structure-review-error");
        assert!(
            error.starts_with("Nothing was changed: the transaction rolled back.")
                && error.contains("invalid input syntax for type integer: \"x2\""),
            "{error}"
        );
    })
    .unwrap();
    let qty_type = || {
        describe(store, &scratch.name).columns[1]
            .column
            .db_type
            .clone()
    };
    assert_eq!(qty_type(), "text");
    assert_eq!(
        scratch.rows("qty", "id"),
        [[Some("12".to_string())], [Some("x2".to_string())]]
    );

    step(cx, window, |window, cx| {
        window.click("structure-review-cancel", cx)
    });
    scratch.run("UPDATE {table} SET qty = '7' WHERE id = 2");
    review(cx);
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    assert_eq!(qty_type(), "integer");
    assert_eq!(
        scratch.rows("qty", "id"),
        [[Some("12".to_string())], [Some("7".to_string())]]
    );
}

#[gpui_kit::test]
fn a_change_to_a_busy_table_gives_up(cx: &mut TestAppContext) {
    busy_table(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_change_to_a_busy_table_gives_up(cx: &mut TestAppContext) {
    busy_table(cx, Store::MariaDb);
}

/// Another session reads the table inside an open transaction, so an added
/// column waits for its lock. The change gives up after a few seconds with
/// a plain message, and goes through once the other session ends.
fn busy_table(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = Scratch::create_in(
        store,
        "p11c_busy",
        "id integer PRIMARY KEY, name varchar(20)",
        "INSERT INTO {table} (id, name) VALUES (1, 'one')",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;
    // Declared after the scratch table, so it lets go of the table before
    // the table is dropped, even when an assertion fails.
    let holder = store.driver();
    let read = format!("SELECT * FROM {}", quoted(store, &scratch.name));
    let session = holder.clone();
    common::block(async move {
        session.execute("BEGIN").await?;
        session.execute(&read).await
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    type_and_enter(cx, window, "extra");
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let error = label(window, "structure-review-error");
        let first = match store {
            Store::Postgres => "Nothing was changed: the transaction rolled back.",
            Store::MariaDb => "Nothing was changed.",
        };
        assert_eq!(
            error,
            format!(
                "{first} The table is busy: another session holds a lock on it, so the \
                 change stopped after waiting 5 seconds."
            )
        );
        assert_eq!(review_cards(window), ["Add column extra"]);
    })
    .unwrap();

    let session = holder.clone();
    common::block(async move { session.execute("ROLLBACK").await }).unwrap();
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let names: Vec<String> = describe(store, &scratch.name)
        .columns
        .into_iter()
        .map(|info| info.column.name)
        .collect();
    assert_eq!(names, ["id", "name", "extra"]);
}

#[gpui_kit::test]
fn a_production_delete_waits_for_the_typed_table_name(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let scratch = items(store, "p11b_prod");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, true);
    let window = fixture.window;

    // A change that deletes nothing asks for no name.
    let note = row_of(cx, window, "note");
    edit(cx, window, note, COMMENT, "kept");
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-review-confirm").is_none());
        assert_ne!(window.find("structure-review-apply").disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-cancel", cx)
    });

    let qty = row_of(cx, window, "qty");
    menu(
        cx,
        window,
        "structure-columns",
        cell_id(qty, NAME),
        "Delete column",
    );
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-review-confirm").is_some());
        assert_eq!(window.find("structure-review-apply").disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-typed", cx);
        window.input(&scratch.name, cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_ne!(window.find("structure-review-apply").disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let names: Vec<String> = describe(store, &scratch.name)
        .columns
        .into_iter()
        .map(|info| info.column.name)
        .collect();
    assert_eq!(names, ["id", "name", "note"]);
}

/// The row whose first cell reads `text` in the list inside `scope`.
fn row_in(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    scope: &'static str,
    text: &str,
) -> usize {
    cx.update_window(window, |_, window, _| {
        column_in(window, scope, 0)
            .iter()
            .position(|shown| shown == text)
            .unwrap_or_else(|| panic!("no line {text} in {scope}"))
    })
    .unwrap()
}

#[gpui_kit::test]
fn indexes_are_added_and_deleted(cx: &mut TestAppContext) {
    indexes(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_indexes_are_added_and_deleted(cx: &mut TestAppContext) {
    indexes(cx, Store::MariaDb);
}

fn indexes(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p11b_idx");
    let old_index = format!("{}_note_idx", scratch.name);
    let quote = |name: &str| dialect(store).quote_ident(name);
    scratch.run(&format!(
        "CREATE INDEX {} ON {{table}} (note)",
        quote(&old_index)
    ));
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;
    step(cx, window, |window, cx| window.click("section-indexes", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(section_label(window, "section-indexes"), "Indexes 2");
    })
    .unwrap();

    let row = row_in(cx, window, "structure-indexes", &old_index);
    menu(
        cx,
        window,
        "structure-indexes",
        cell_id(row, 0),
        "Delete index",
    );

    // The index is named after its table and the columns in the order they
    // were picked; UNIQUE makes it a key.
    open_add_index(cx, window);
    add_index_column(cx, window, "qty");
    add_index_column(cx, window, "name");
    step(cx, window, |window, cx| {
        window.click("structure-index-unique", cx)
    });
    let new_index = format!("{}_qty_name_key", scratch.name);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-index-name").value(),
            Some(new_index.as_str())
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-index-add", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-index-card").is_none());
        assert_eq!(section_label(window, "section-indexes"), "Indexes 3");
        assert_eq!(label(window, "structure-pending"), "2 changes");
    })
    .unwrap();
    let row = row_in(cx, window, "structure-indexes", &new_index);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-indexes", row, 1).as_deref(),
            Some("qty, name")
        );
        assert_eq!(
            cell_in(window, "structure-indexes", row, 2).as_deref(),
            Some("Unique")
        );
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [
                format!("Delete index {old_index}"),
                format!("Add index {new_index}")
            ]
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });

    let indexes = describe(store, &scratch.name).indexes;
    assert!(indexes.iter().all(|index| index.name != old_index));
    let added = indexes
        .iter()
        .find(|index| index.name == new_index)
        .expect("the new index");
    assert!(added.unique);
    assert_eq!(added.columns, ["qty", "name"]);
    cx.update_window(window, |_, window, _| {
        assert_eq!(section_label(window, "section-indexes"), "Indexes 2");
    })
    .unwrap();
}

/// Opens Add index from its button in the Indexes section.
pub fn open_add_index(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| {
        window.click("structure-add-index", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-index-card").is_some()
    });
}

/// Types a column's name in the open Add index and takes it with Enter.
pub fn add_index_column(cx: &mut TestAppContext, window: AnyWindowHandle, column: &str) {
    step(cx, window, |window, cx| window.input(column, cx));
    step(cx, window, |window, cx| window.press("enter", cx));
}

/// Clicks dropdown `button` of the foreign key popover, then the option
/// `item` of its list, which starts with `list`.
pub fn pick(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    button: impl Into<ElementId>,
    list: &str,
    item: &str,
) {
    let button = button.into();
    step(cx, window, |window, cx| window.click(button, cx));
    let option = format!("{list}:{item}");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(option.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(option, cx));
}

/// A table `zone` with ids 1 and 2, and `items` whose `zone_id` holds 1, 9
/// and NULL: one row would have no match.
fn zones_and_items(store: Store) -> (Scratch, Scratch) {
    let zones = Scratch::create_in(
        store,
        "p11b_zone",
        "id integer PRIMARY KEY, label varchar(20)",
        "INSERT INTO {table} (id, label) VALUES (1, 'north'), (2, 'south')",
    );
    let items = Scratch::create_in(
        store,
        "p11b_fki",
        "id integer PRIMARY KEY, zone_id integer",
        "INSERT INTO {table} (id, zone_id) VALUES (1, 1), (2, 9), (3, NULL)",
    );
    (zones, items)
}

/// Points `zone_id` at `zones` . `id` from its own row.
fn draft_zone_key(cx: &mut TestAppContext, window: AnyWindowHandle, store: Store, zones: &str) {
    draft_key(cx, window, store, "zone_id", zones, "id");
}

/// Points column `ours` at `theirs` . `columns` from its own row: a click on
/// its Foreign key cell, the table's name, and Enter.
pub fn draft_key(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    store: Store,
    ours: &str,
    theirs: &str,
    columns: &str,
) {
    step(cx, window, |window, cx| window.click("section-columns", cx));
    let row = row_of(cx, window, ours);
    open_cell(cx, window, row, FOREIGN_KEY);
    step(cx, window, |window, cx| window.input(theirs, cx));
    let target = format!("structure-fk:{}.{theirs}.{columns}", store.schema());
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window
            .try_find(target.clone())
            .is_some_and(|found| found.selected() == Some(true))
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-details").is_some()
    });
}

#[gpui_kit::test]
fn foreign_keys_are_checked_added_and_deleted(cx: &mut TestAppContext) {
    foreign_keys(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_foreign_keys_are_checked_added_and_deleted(cx: &mut TestAppContext) {
    foreign_keys(cx, Store::MariaDb);
}

fn foreign_keys(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let (zones, items) = zones_and_items(store);
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &items.name, false);
    let window = fixture.window;

    // One click, the table, Enter: the key is drafted, and the rows without
    // a match are counted.
    draft_zone_key(cx, window, store, &zones.name);
    let one_row = format!("1 row has no match in {}", zones.name);
    let name = format!("{}_zone_id_fkey", items.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "structure-key-check-result") == one_row
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-pending"), "1 change");
        assert_eq!(
            window.find("structure-key-name").value(),
            Some(name.as_str())
        );
        assert_eq!(
            label(window, "structure-key-target"),
            format!("{}.{}.id", store.schema(), zones.name)
        );
    })
    .unwrap();
    pick(
        cx,
        window,
        "structure-key-on-delete",
        "structure-key-rule",
        "SET NULL",
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-key-on-delete"),
            "ON DELETE SET NULL"
        );
        assert_eq!(label(window, "structure-key-check-result"), one_row);
        assert_eq!(
            column_in(window, "structure-columns", FOREIGN_KEY),
            ["", &format!("{}.id SET NULL", zones.name)]
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-popover").is_none());
        window.click("section-foreign-keys", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            section_label(window, "section-foreign-keys"),
            "Foreign keys 1"
        );
        assert_eq!(column_in(window, "structure-points-to", 0), ["zone_id"]);
        assert_eq!(
            cell_in(window, "structure-points-to", 0, 3).as_deref(),
            Some("SET NULL")
        );
    })
    .unwrap();

    // Review keeps the count on the card; the server refuses the key.
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [format!("Add foreign key zone_id  →  {} . id", zones.name)]
        );
        assert_eq!(
            label(window, ("structure-review-check-line", 0usize)),
            one_row
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review-error").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("structure-review-cancel", cx)
    });
    assert!(describe(store, &items.name).foreign_keys.is_empty());

    // Without the row that has no match, the key applies.
    items.run("DELETE FROM {table} WHERE id = 2");
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let keys = describe(store, &items.name).foreign_keys;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].name, name);
    assert_eq!(keys[0].referenced_table.name, zones.name);
    assert_eq!(
        keys[0].on_delete,
        krust_core::sql::ReferentialAction::SetNull
    );

    // Delete it from its line's menu.
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        column_in(window, "structure-points-to", 0) == ["zone_id"]
    });
    menu(
        cx,
        window,
        "structure-points-to",
        cell_id(0, 0),
        "Delete foreign key",
    );
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [format!("Delete foreign key {}_zone_id_fkey", items.name)]
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && label(window, "section-foreign-keys") == "Foreign keys 0"
    });
    assert!(describe(store, &items.name).foreign_keys.is_empty());

    // "Show 1 row" opens a query tab that lists it.
    items.run("INSERT INTO {table} (id, zone_id) VALUES (4, 7)");
    draft_zone_key(cx, window, store, &zones.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "structure-key-check-result") == one_row
    });
    step(cx, window, |window, cx| {
        window.click("structure-key-show-rows", cx)
    });
    let editor = cx
        .read(|cx| fixture.shell.read(cx).active_sql_editor())
        .expect("a query tab opened");
    let sql = cx.read(|cx| editor.read(cx).editor().read(cx).text().to_string());
    assert!(sql.contains("NOT EXISTS"), "{sql}");
    assert!(sql.contains(&quoted(store, &zones.name)), "{sql}");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
    });
    step(cx, window, |window, cx| window.click("sql-run", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-result-tab:0").contains("1 row")
    });
}

#[gpui_kit::test]
fn a_composite_key_is_checked_and_added(cx: &mut TestAppContext) {
    composite_key(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_composite_key_is_checked_and_added(cx: &mut TestAppContext) {
    composite_key(cx, Store::MariaDb);
}

/// The label of the element `id`, or `None` while it is not drawn.
fn shown(window: &mut Window, id: impl Into<ElementId>) -> Option<String> {
    window
        .try_find(id.into())
        .and_then(|found| found.label().map(str::to_owned))
}

/// A key of two columns to a table whose primary key has two: picking the
/// table offers the second pair, the count covers both, a type difference is
/// flagged on its pair, and the key applies once the row without a match is
/// gone.
fn composite_key(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let zones = Scratch::create_in(
        store,
        "p11c_czone",
        "id integer, region integer, label varchar(20), PRIMARY KEY (id, region)",
        "INSERT INTO {table} (id, region, label) VALUES (1, 10, 'north'), (2, 20, 'south')",
    );
    // Row 2 has no zone (2, 99); row 3 has a NULL, which a key does not check.
    let items = Scratch::create_in(
        store,
        "p11c_citem",
        "id integer PRIMARY KEY, zone_id integer, region integer, note varchar(20)",
        "INSERT INTO {table} (id, zone_id, region, note) VALUES \
         (1, 1, 10, 'a'), (2, 2, 99, 'b'), (3, 1, NULL, 'c')",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &items.name, false);
    let window = fixture.window;

    draft_key(cx, window, store, "zone_id", &zones.name, "(id, region)");
    let ours = |pair: usize| ElementId::from(("structure-key-ours", pair));
    let theirs = |pair: usize| ElementId::from(("structure-key-theirs", pair));
    let one_row = format!("1 row has no match in {}", zones.name);
    let counted = |window: &mut Window| {
        shown(window, "structure-key-check-result").as_deref() == Some(one_row.as_str())
    };
    common::settle(cx, window, LIVE_WAIT, |window, _| counted(window));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            shown(window, ours(1)).as_deref(),
            Some("region"),
            "our column of the same name fills the second pair"
        );
        assert_eq!(shown(window, theirs(1)).as_deref(), Some("region"));
        assert!(
            window
                .try_find(("structure-key-mismatch", 0usize))
                .is_none()
        );
        // The key shows on both of its columns.
        assert_eq!(
            column_in(window, "structure-columns", FOREIGN_KEY),
            [
                "",
                &format!("{}.id NO ACTION", zones.name),
                &format!("{}.region NO ACTION", zones.name),
                ""
            ]
        );
    })
    .unwrap();

    // A type difference shows on its pair, and the made-up name follows.
    pick(cx, window, ours(1), "structure-key-column", "note");
    cx.update_window(window, |_, window, _| {
        let mismatch = label(window, ("structure-key-mismatch", 0usize));
        assert!(
            mismatch.starts_with("Types differ: note ") && mismatch.contains(" and region "),
            "{mismatch}"
        );
        assert_eq!(
            window.find("structure-key-name").value(),
            Some(format!("{}_zone_id_note_fkey", items.name).as_str())
        );
    })
    .unwrap();
    pick(cx, window, ours(1), "structure-key-column", "region");

    // A third pair asks for our column at once, then for theirs. It is not
    // in the key until it has both.
    step(cx, window, |window, cx| {
        window.click("structure-key-add-pair", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-column:note").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(shown(window, ours(2)).as_deref(), Some("Pick a column"));
        assert_eq!(shown(window, theirs(2)).as_deref(), Some("Pick a column"));
        assert!(
            window.try_find("structure-key-column:zone_id").is_none(),
            "a column goes into a key once"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.input("note", cx);
        window.press("enter", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-column:label").is_some()
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(shown(window, ours(2)).as_deref(), Some("note"));
        assert_eq!(
            label(window, "structure-pending"),
            "1 change",
            "Escape closed the list alone"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click(ElementId::from(("structure-key-remove-pair", 2usize)), cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(ours(2)).is_none() && counted(window)
    });

    step(cx, window, |window, cx| {
        window.click("section-foreign-keys", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            column_in(window, "structure-points-to", 0),
            ["zone_id, region"]
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [format!(
                "Add foreign key zone_id, region  →  {} . (id, region)",
                zones.name
            )]
        );
        assert_eq!(
            label(window, ("structure-review-check-line", 0usize)),
            one_row
        );
    })
    .unwrap();
    items.run("DELETE FROM {table} WHERE id = 2");
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let [key] = describe(store, &items.name)
        .foreign_keys
        .try_into()
        .unwrap();
    assert_eq!(key.name, format!("{}_zone_id_region_fkey", items.name));
    let pairs: Vec<(&str, &str)> = key
        .columns
        .iter()
        .map(|pair| (pair.column.as_str(), pair.referenced_column.as_str()))
        .collect();
    assert_eq!(pairs, [("zone_id", "id"), ("region", "region")]);
    assert_eq!(key.referenced_table.name, zones.name);
}

#[gpui_kit::test]
fn a_rename_carries_into_drafted_indexes_and_keys(cx: &mut TestAppContext) {
    rename_carries(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_rename_carries_into_drafted_indexes_and_keys(cx: &mut TestAppContext) {
    rename_carries(cx, Store::MariaDb);
}

/// A new column and a column the table has are renamed after a drafted
/// index and a drafted key name them; the index and the key run with the
/// new names.
fn rename_carries(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let zones = Scratch::create_in(
        store,
        "p11c_rzone",
        "id integer PRIMARY KEY",
        "INSERT INTO {table} (id) VALUES (1)",
    );
    let scratch = items(store, "p11c_ren");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;

    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    type_and_enter(cx, window, "tag");
    let tag = row_of(cx, window, "tag");
    edit(cx, window, tag, TYPE, "integer");
    // An index on the new `tag` and on `name`, in that order.
    step(cx, window, |window, cx| window.click("section-indexes", cx));
    open_add_index(cx, window);
    add_index_column(cx, window, "tag");
    add_index_column(cx, window, "name");
    step(cx, window, |window, cx| {
        window.click("structure-index-add", cx)
    });
    draft_key(cx, window, store, "tag", &zones.name, "id");
    step(cx, window, |window, cx| window.press("escape", cx));

    // Both columns get new names after the index and the key name them.
    step(cx, window, |window, cx| window.click("section-columns", cx));
    let name = row_of(cx, window, "name");
    edit(cx, window, tag, NAME, "zone_id");
    edit(cx, window, name, NAME, "title");

    let index = format!("{}_tag_name_idx", scratch.name);
    step(cx, window, |window, cx| window.click("section-indexes", cx));
    let row = row_in(cx, window, "structure-indexes", &index);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-indexes", row, 1).as_deref(),
            Some("zone_id, title")
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("section-foreign-keys", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(column_in(window, "structure-points-to", 0), ["zone_id"]);
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [
                "Change column name".to_string(),
                "Add column zone_id".to_string(),
                format!("Add index {index}"),
                format!("Add foreign key zone_id  →  {} . id", zones.name),
            ]
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });

    let details = describe(store, &scratch.name);
    let added = details
        .indexes
        .iter()
        .find(|found| found.name == index)
        .expect("the new index");
    assert_eq!(added.columns, ["zone_id", "title"]);
    let [key] = details.foreign_keys.as_slice() else {
        panic!("one key: {:?}", details.foreign_keys);
    };
    assert_eq!(key.columns[0].column, "zone_id");
    assert_eq!(key.referenced_table.name, zones.name);
}

#[gpui_kit::test]
fn a_production_key_is_checked_only_when_asked(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let (zones, items) = zones_and_items(store);
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &items.name, true);
    let window = fixture.window;
    draft_zone_key(cx, window, store, &zones.name);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-key-check-result"),
            "Not checked yet"
        );
        assert!(window.try_find("structure-key-check").is_some());
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    let line = ElementId::from(("structure-review-check-line", 0usize));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, line.clone()),
            "Not checked yet: Production rows are checked only when you ask."
        );
        assert_ne!(
            window.find("structure-review-apply").disabled(),
            Some(true),
            "an unchecked key does not block Apply"
        );
        assert!(window.try_find("structure-review-confirm").is_none());
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click(ElementId::from(("structure-review-check", 0usize)), cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window
            .try_find(line.clone())
            .and_then(|found| found.label().map(str::to_owned))
            .is_some_and(|text| text == format!("1 row has no match in {}", zones.name))
    });
}

/// Right-clicks tree row `row`, then clicks the menu item labelled `item`.
pub fn tree_menu(cx: &mut TestAppContext, window: AnyWindowHandle, row: String, item: &str) {
    let row = ElementId::from(SharedString::from(row));
    step(cx, window, |window, cx| window.right_click(row, cx));
    step(cx, window, |window, cx| {
        let found = window.within("popup-menu").find_by_label(item);
        let id = found.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

fn tab_titles(cx: &mut TestAppContext, fixture: &Fixture) -> Vec<String> {
    cx.read(|cx| {
        fixture
            .shell
            .read(cx)
            .tab_targets()
            .iter()
            .map(|target| target.title().to_string())
            .collect()
    })
}

/// The tables the connection's saved workspace reopens.
fn saved_tables(dir: &Path) -> Vec<String> {
    let id = krust_core::model::ConnectionId::new("c-local-dev");
    krust_core::workspace::Workspace::load(dir, &id)
        .tabs
        .into_iter()
        .filter_map(|tab| match tab {
            krust_core::workspace::SavedTab::Table { name, .. } => Some(name),
            _ => None,
        })
        .collect()
}

/// Drops table `name` when the test ends, however it ends.
pub struct DropTable(pub Store, pub String);

impl Drop for DropTable {
    fn drop(&mut self) {
        let sql = format!("DROP TABLE IF EXISTS {}", quoted(self.0, &self.1));
        let driver = self.0.driver();
        if let Err(error) = common::block(async move { driver.execute(&sql).await }) {
            eprintln!("could not drop {}: {error}", self.1);
        }
    }
}

#[gpui_kit::test]
fn a_new_table_is_created_from_its_tab(cx: &mut TestAppContext) {
    new_table(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_new_table_is_created_from_its_tab(cx: &mut TestAppContext) {
    new_table(cx, Store::MariaDb);
}

fn new_table(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p11b_host");
    let name = format!("{}_new", scratch.name);
    let _drop = DropTable(store, name.clone());
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, false);
    let window = fixture.window;

    tree_menu(
        cx,
        window,
        format!("schema:{}", store.schema()),
        "New table",
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-table-name").focused(),
            Some(true),
            "New table name box should be focused after opening from the tree menu"
        );
        assert_eq!(column_in(window, "structure-columns", 0), ["id"]);
        let auto_term = match store {
            Store::Postgres => "IDENTITY",
            Store::MariaDb => "AUTO_INCREMENT",
        };
        assert_eq!(
            cell_in(window, "structure-columns", 0, DEFAULT).as_deref(),
            Some(auto_term)
        );
        assert_eq!(
            cell_in(window, "structure-columns", 0, KEY).as_deref(),
            Some("PRIMARY KEY")
        );
        assert_eq!(window.find("view-data").disabled(), Some(true));
        assert_eq!(
            window.find("structure-review-open").disabled(),
            Some(true),
            "Review SQL waits for a name"
        );
    })
    .unwrap();
    assert_eq!(
        tab_titles(cx, &fixture),
        [scratch.name.clone(), "New table".into()]
    );
    assert_eq!(
        saved_tables(dir.path()),
        std::slice::from_ref(&scratch.name)
    );

    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    type_and_enter(cx, window, "title");
    step(cx, window, |window, cx| {
        window.click("structure-table-name", cx);
        window.input(&name, cx);
    });
    step(cx, window, |window, cx| window.click("section-indexes", cx));
    open_add_index(cx, window);
    add_index_column(cx, window, "title");
    step(cx, window, |window, cx| {
        window.click("structure-index-add", cx)
    });
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [
                format!("Create table {name}"),
                format!("Add index {name}_title_idx")
            ]
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-table-name").is_none()
            && window.try_find("structure-pending").is_none()
    });

    // The tab is the table's now, Data reads it, and the workspace keeps it.
    assert_eq!(
        tab_titles(cx, &fixture),
        [scratch.name.clone(), name.clone()]
    );
    assert_eq!(
        saved_tables(dir.path()),
        [scratch.name.clone(), name.clone()]
    );
    let details = describe(store, &name);
    let columns: Vec<&str> = details
        .columns
        .iter()
        .map(|info| info.column.name.as_str())
        .collect();
    assert_eq!(columns, ["id", "title"]);
    assert_eq!(details.primary_key, ["id"]);
    assert!(
        details
            .indexes
            .iter()
            .any(|index| index.name == format!("{name}_title_idx"))
    );
    cx.update_window(window, |_, window, _| {
        assert_ne!(window.find("view-data").disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| window.click("view-data", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure").is_none(), "Data shows");
    })
    .unwrap();
    let item = format!("table:{}.{name}", store.schema());
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window
            .try_find(ElementId::from(SharedString::from(item.clone())))
            .is_some()
    });
}

#[gpui_kit::test]
fn a_table_is_renamed_and_deleted_from_the_tree(cx: &mut TestAppContext) {
    rename_and_delete(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_table_is_renamed_and_deleted_from_the_tree(cx: &mut TestAppContext) {
    rename_and_delete(cx, Store::MariaDb);
}

/// On a Production connection: a rename applies at once, a delete waits
/// for the table's typed name. The open tab follows the rename and closes
/// with the delete.
fn rename_and_delete(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "p11b_ren");
    let renamed = format!("{}_b", scratch.name);
    let _drop = DropTable(store, renamed.clone());
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &scratch.name, true);
    let window = fixture.window;
    let schema = store.schema();

    tree_menu(
        cx,
        window,
        format!("table:{schema}.{}", scratch.name),
        "Rename table",
    );
    step(cx, window, |window, cx| {
        window.click("structure-rename", cx);
        window.press("ctrl-a", cx);
        window.input(&renamed, cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [format!("Rename table {}  →  {renamed}", scratch.name)]
        );
        assert!(window.try_find("structure-review-confirm").is_none());
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    let item = |name: &str| ElementId::from(SharedString::from(format!("table:{schema}.{name}")));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none() && window.try_find(item(&renamed)).is_some()
    });
    assert_eq!(tab_titles(cx, &fixture), std::slice::from_ref(&renamed));
    assert_eq!(saved_tables(dir.path()), std::slice::from_ref(&renamed));
    assert_eq!(describe(store, &renamed).columns.len(), 4);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        column_in(window, "structure-columns", 0) == ["id", "name", "note", "qty"]
    });

    tree_menu(
        cx,
        window,
        format!("table:{schema}.{renamed}"),
        "Delete table",
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(review_cards(window), [format!("Delete table {renamed}")]);
        assert!(window.try_find("structure-review-confirm").is_some());
        assert_eq!(window.find("structure-review-apply").disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-review-typed", cx);
        window.input(&renamed, cx);
    });
    step(cx, window, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none() && window.try_find(item(&renamed)).is_none()
    });
    assert!(tab_titles(cx, &fixture).is_empty());
    assert!(saved_tables(dir.path()).is_empty());
    assert!(describe(store, &renamed).columns.is_empty());
}

#[gpui_kit::test]
fn inline_editor_matches_structure_cell_text_size_and_padding(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "f15_struct");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;

    // Type, Default, Key and Foreign key open a popover instead.
    for (row, col, expected_text, expected_px, replacement) in [
        (1usize, NAME, "name", 13.0f32, "title"),
        (2usize, NAME, "note", 13.0f32, "remark"),
    ] {
        step(cx, window, |window, cx| {
            window
                .within("structure-columns")
                .double_click(cell_id(row, col), cx)
        });
        cx.update_window(window, |_, window, cx| {
            let cell_bounds = window
                .within("structure-columns")
                .find(cell_id(row, col))
                .bounds();
            let editor_bounds = window.find("structure-editor").bounds();
            let browser = fixture
                .shell
                .read(cx)
                .active_table_browser()
                .expect("table tab is active");
            let input = browser
                .read(cx)
                .active_inline_input(cx)
                .expect("structure inline editor is open");
            let state = input.read(cx);
            assert_eq!(state.value().as_ref(), expected_text);

            let text_bounds = state
                .range_to_bounds(&(0..expected_text.len()))
                .expect("editor text is laid out");
            let expected_width = px(0.6 * expected_px * expected_text.len() as f32);
            assert!(
                (text_bounds.size.width - expected_width).abs() < px(0.1),
                "expected {expected_px} px glyph width {expected_width:?} for col {col} ({expected_text:?}), got {:?}",
                text_bounds.size.width
            );

            let left_inset = state
                .text_bounds()
                .expect("editor text bounds")
                .origin
                .x
                - cell_bounds.origin.x;
            assert!(
                (left_inset - px(8.)).abs() < px(0.5),
                "expected 8 px cell left inset (1 px border + 7 px pad), got {left_inset:?}"
            );

            let inner_height = editor_bounds.size.height - px(2.);
            let input_height = window.find("structure-input").bounds().size.height;
            assert!(
                (input_height - inner_height).abs() < px(0.5),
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
            assert!(window.try_find("structure-editor").is_none());
            assert_eq!(
                cell_in(window, "structure-columns", row, col).as_deref(),
                Some(replacement)
            );
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn structure_review_sizes_filters_and_highlights_sql(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = Scratch::create(
        "f16_struct",
        "id integer PRIMARY KEY, \
         alpha_col text, \
         beta_col text, \
         gamma_col text, \
         long_structure_column_name_for_wrapping_sql_preview text",
        "INSERT INTO {table} (id, alpha_col) VALUES (1, 'a')",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;

    // Stage 4 changes: edit 3 existing columns (including a very long comment on the
    // long-named column so the ALTER/COMMENT SQL wraps) and delete beta_col.
    edit(cx, window, 1, TYPE, "varchar(64)");
    edit(cx, window, 3, COMMENT, "gamma note");
    edit(
        cx,
        window,
        4,
        COMMENT,
        "A deliberately long column comment explaining the business purpose in full detail so the generated COMMENT ON COLUMN statement wraps cleanly inside the review SQL editor",
    );
    menu(
        cx,
        window,
        "structure-columns",
        cell_id(2, NAME),
        "Delete column",
    );

    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        let dialog_bounds = window.find("structure-review").bounds();
        assert!(
            dialog_bounds.size.width > px(780.),
            "structure review dialog should widen past fixed 780 px, got {:?}",
            dialog_bounds.size.width
        );
        assert_eq!(
            review_cards(window),
            [
                "Delete column beta_col",
                "Change column alpha_col",
                "Change column gamma_col",
                "Change column long_structure_column_name_for_wrapping_sql_preview",
            ]
        );
    })
    .unwrap();

    // Filter to gamma_col, check count suffix and original card index, then Undo.
    step(cx, window, |window, cx| {
        window.click("structure-review-search", cx);
        window.input("gamma_col", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-review-search-count"), "1 of 4");
        assert!(
            window
                .try_find(ElementId::from(("structure-review-card", 2usize)))
                .is_some()
        );
        assert!(
            window
                .try_find(ElementId::from(("structure-review-card", 0usize)))
                .is_none()
        );
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click(ElementId::from(("structure-review-undo", 2usize)), cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-review-search-count"), "0 of 3");
        assert_eq!(label(window, "structure-pending"), "3 changes");
    })
    .unwrap();

    // Clear search and expand SQL preview.
    step(cx, window, |window, cx| {
        window.click("structure-review-search", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
    });
    step(cx, window, |window, cx| {
        if window.try_find("structure-review-sql").is_none() {
            window.click("structure-review-sql-toggle", cx);
        }
    });

    let expected_sql = cx
        .update_window(window, |_, window, cx| {
            assert!(window.try_find("structure-review-search-count").is_none());
            let expected = label(window, "structure-review-sql");
            assert!(expected.contains("COMMENT ON COLUMN"));
            let editor_el = window
                .within("structure-review-sql")
                .try_find("input-state")
                .expect("Structure SQL preview must render an Editor, not plain divs");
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
                .expect("structure review SQL editor is active");
            let state = sql_editor.read(cx);
            assert_eq!(state.language_name(), "sql");
            assert!(
                state.line_number_width() <= px(8.),
                "expected no line-number gutter, got {:?}",
                state.line_number_width()
            );
            assert!(
                state.display_map().wrap_row_count() > expected.lines().count(),
                "long DDL statement should soft-wrap inside the Structure SQL preview editor"
            );
            expected
        })
        .unwrap();

    // Typing into the read-only SQL preview leaves its text unchanged.
    step(cx, window, |window, cx| {
        window
            .within("structure-review-sql")
            .click("input-state", cx);
        window.input("ZZZ", cx);
    });
    cx.update_window(window, |_, window, _| {
        let editor_el = window.within("structure-review-sql").find("input-state");
        assert_eq!(editor_el.value(), Some(expected_sql.as_str()));
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_key_search_respects_the_database_filter_and_set_null_needs_a_nullable_column(
    cx: &mut TestAppContext,
) {
    if !common::live() {
        return;
    }
    struct HiddenDb {
        name: String,
        driver: std::sync::Arc<dyn krust_core::sql::SqlDriver>,
    }
    impl Drop for HiddenDb {
        fn drop(&mut self) {
            let sql = format!(
                "DROP DATABASE IF EXISTS {}",
                self.driver.dialect().quote_ident(&self.name)
            );
            let driver = self.driver.clone();
            let _ = common::block(async move { driver.execute(&sql).await });
        }
    }
    let root_config = krust_core::model::SqlConfig {
        port: 13306,
        user: "root".into(),
        database: Some("krust".into()),
        ..common::dev_postgres()
    };
    let root_driver = common::block({
        let cfg = root_config.clone();
        async move {
            let driver = krust_core::sql::mariadb::MariaDbDriver::connect(
                &cfg,
                Some(&krust_core::model::Secret::new("krust-dev-root")),
            )
            .await?;
            Ok::<_, krust_core::sql::SqlError>(
                std::sync::Arc::new(driver) as std::sync::Arc<dyn krust_core::sql::SqlDriver>
            )
        }
    })
    .expect("connect to dev MariaDB as root");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000;
    let hidden_db = HiddenDb {
        name: format!("fk_hidden_{}_{unique}", std::process::id()),
        driver: root_driver.clone(),
    };
    let hidden_table = format!("secret_parent_{unique}");
    {
        let qdb = root_driver.dialect().quote_ident(&hidden_db.name);
        let qtbl = root_driver.dialect().quote_ident(&hidden_table);
        let create_db = format!("CREATE DATABASE {qdb}");
        let create_tbl = format!("CREATE TABLE {qdb}.{qtbl} (id int PRIMARY KEY)");
        common::block(async move {
            root_driver.execute(&create_db).await?;
            root_driver.execute(&create_tbl).await?;
            Ok::<_, krust_core::sql::SqlError>(())
        })
        .expect("create hidden MariaDB database and table");
    }

    let scratch = Scratch::create_in(
        Store::MariaDb,
        "fk_filter",
        "id int AUTO_INCREMENT PRIMARY KEY, owner_id int NOT NULL",
        "",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let config = krust_core::model::SqlConfig {
        shown_schemas: Some(std::collections::BTreeSet::from(["krust".to_string()])),
        ..root_config
    };
    let conn_id = krust_core::model::ConnectionId::new("c-fk-filter");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections
                .save(
                    krust_core::model::Connection {
                        id: conn_id.clone(),
                        name: "Filtered MariaDB".into(),
                        color: krust_core::model::ColorPreset::Teal,
                        icon: "database".into(),
                        production: false,
                        config: krust_core::model::ConnectionConfig::MariaDb(config),
                    },
                    krust_core::connections::PasswordChange::Set(krust_core::model::Secret::new(
                        "krust-dev-root",
                    )),
                    krust_core::connections::PasswordChange::Keep,
                    cx,
                )
                .unwrap();
        });
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(format!("rail:{}", conn_id.as_str()), cx);
    })
    .unwrap();
    let table_id = format!("table:krust.{}", scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(table_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(table_id.clone(), cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("view-structure").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("view-structure", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell_in(window, "structure-columns", 1, 0).is_some()
    });

    // The search lists keys once the catalog is read, and none of the table
    // in the hidden database.
    open_cell(cx, window, 1, FOREIGN_KEY);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-fk:status").is_none()
            && label(window, "structure-fk:count").ends_with("PRIMARY KEY or UNIQUE columns")
    });
    step(cx, window, |window, cx| window.input(&hidden_table, cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-fk:status"),
            "No matches",
            "table `{}` in hidden database `{}` must not appear",
            hidden_table,
            hidden_db.name
        );
    })
    .unwrap();

    // `owner_id` is NOT NULL, so `SET NULL` is off and says why.
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.input(&scratch.name, cx);
        window.press("enter", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-on-delete").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("structure-key-on-delete", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-rule:CASCADE").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let set_null = window.find("structure-key-rule:SET NULL");
        assert_eq!(set_null.disabled(), Some(true));
        assert_eq!(set_null.description(), Some("FK column is NOT NULL"));
        let cascade = window.find("structure-key-rule:CASCADE");
        assert_ne!(cascade.disabled(), Some(true));
        assert!(
            window.try_find("structure-key-rule:SET DEFAULT").is_none(),
            "MariaDB does not keep SET DEFAULT"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_table_schema_picker_is_searchable_and_filtered(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    struct ScratchDbs {
        names: Vec<String>,
        driver: std::sync::Arc<dyn krust_core::sql::SqlDriver>,
    }
    impl Drop for ScratchDbs {
        fn drop(&mut self) {
            for name in &self.names {
                let sql = format!(
                    "DROP DATABASE IF EXISTS {}",
                    self.driver.dialect().quote_ident(name)
                );
                let driver = self.driver.clone();
                let _ = common::block(async move { driver.execute(&sql).await });
            }
        }
    }
    let root_config = krust_core::model::SqlConfig {
        port: 13306,
        user: "root".into(),
        database: Some("krust".into()),
        ..common::dev_postgres()
    };
    let root_driver = common::block({
        let cfg = root_config.clone();
        async move {
            let driver = krust_core::sql::mariadb::MariaDbDriver::connect(
                &cfg,
                Some(&krust_core::model::Secret::new("krust-dev-root")),
            )
            .await?;
            Ok::<_, krust_core::sql::SqlError>(
                std::sync::Arc::new(driver) as std::sync::Arc<dyn krust_core::sql::SqlDriver>
            )
        }
    })
    .expect("connect to dev MariaDB as root");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000;
    let shown_alt = format!("nt_alt_{}_{unique}", std::process::id());
    let hidden_db = format!("nt_hid_{}_{unique}", std::process::id());
    let _dbs = ScratchDbs {
        names: vec![shown_alt.clone(), hidden_db.clone()],
        driver: root_driver.clone(),
    };
    {
        let q1 = root_driver.dialect().quote_ident(&shown_alt);
        let q2 = root_driver.dialect().quote_ident(&hidden_db);
        common::block(async move {
            root_driver
                .execute(&format!("CREATE DATABASE {q1}"))
                .await?;
            root_driver
                .execute(&format!("CREATE DATABASE {q2}"))
                .await?;
            Ok::<_, krust_core::sql::SqlError>(())
        })
        .expect("create scratch MariaDB databases");
    }

    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let config = krust_core::model::SqlConfig {
        shown_schemas: Some(std::collections::BTreeSet::from([
            "krust".to_string(),
            shown_alt.clone(),
        ])),
        ..root_config
    };
    let conn_id = krust_core::model::ConnectionId::new("c-nt-schema");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections
                .save(
                    krust_core::model::Connection {
                        id: conn_id.clone(),
                        name: "Filtered MariaDB".into(),
                        color: krust_core::model::ColorPreset::Teal,
                        icon: "database".into(),
                        production: false,
                        config: krust_core::model::ConnectionConfig::MariaDb(config),
                    },
                    krust_core::connections::PasswordChange::Set(krust_core::model::Secret::new(
                        "krust-dev-root",
                    )),
                    krust_core::connections::PasswordChange::Keep,
                    cx,
                )
                .unwrap();
        });
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(format!("rail:{}", conn_id.as_str()), cx);
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("schema:krust").is_some()
    });
    let quick_open = if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-p"
    };
    step(cx, window, |window, cx| {
        window.press(quick_open, cx);
    });
    step(cx, window, |window, cx| {
        window.input("New table", cx);
    });
    step(cx, window, |window, cx| {
        window.press("enter", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-table-schema").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-table-schema").value(),
            Some("in krust")
        );
    })
    .unwrap();

    // Open searchable schema dropdown, confirm hidden DB is absent, type to narrow, press Enter.
    step(cx, window, |window, cx| {
        window.click("structure-table-schema", cx);
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("structure-table-schema-option:{hidden_db}"))
                .is_none(),
            "hidden database `{hidden_db}` must stay out of New table schema picker"
        );
        window.input(&shown_alt, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("structure-table-schema-option:{shown_alt}"))
                .is_some(),
            "matching schema `{shown_alt}` should remain visible"
        );
        assert!(
            window
                .try_find("structure-table-schema-option:krust")
                .is_none(),
            "non-matching schema `krust` should be filtered out"
        );
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let expected = format!("in {shown_alt}");
        assert_eq!(
            window.find("structure-table-schema").value(),
            Some(expected.as_str())
        );
    })
    .unwrap();
}

/// F17: undo and redo work on Structure drafts too, one user action at a
/// time, and a discard can be taken back.
#[gpui_kit::test]
fn undo_and_redo_step_through_structure_drafts(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    let scratch = items(Store::Postgres, "f17_structure");
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), Store::Postgres, &scratch.name, false).window;

    let note = row_of(cx, window, "note");
    edit(cx, window, note, NAME, "remark");
    let qty = row_of(cx, window, "qty");
    menu(
        cx,
        window,
        "structure-columns",
        cell_id(qty, NAME),
        "Delete column",
    );
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "2 changes");
        assert_eq!(label(window, "undo-step"), "Undo delete column qty");
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "1 change");
        assert_eq!(label(window, "undo-step"), "Undo rename note");
        assert_eq!(label(window, "redo-step"), "Redo delete column qty");
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-pending").is_none());
        assert_eq!(
            cell_in(window, "structure-columns", note, NAME).as_deref(),
            Some("note")
        );
        window.press(redo, cx);
    });
    step(cx, window, |window, cx| window.click("redo-step", cx));
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "2 changes");
        window.click("structure-discard", cx);
    });
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-pending").is_none());
        assert_eq!(label(window, "undo-step"), "Undo discard 2 changes");
        window.press(undo, cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "2 changes");
        assert_eq!(
            cell_in(window, "structure-columns", note, NAME).as_deref(),
            Some("remark")
        );
        window.click("structure-review-open", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            ["Delete column qty", "Change column note"]
        );
    })
    .unwrap();
}
