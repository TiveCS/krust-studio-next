//! Table structure editing (`P11`): the Structure view of a table tab,
//! driven through the real window against the dev Postgres and MariaDB in
//! `dev/compose.yaml`. Every test here is live: it runs when `KRUST_LIVE=1`.
//! Each test works on scratch tables of its own and drops them, so the seed
//! tables stay as seeded.

use std::path::Path;

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, SharedString, TestAppContext, Window,
    test::TestWindowExt as _,
};
use krust_core::sql::{Dialect, TableRef};

use crate::common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell_id, label};

/// Runs one step in the window, then lets the app settle, so events that a
/// step emits reach their subscribers before the next step.
fn step(cx: &mut TestAppContext, window: AnyWindowHandle, act: impl FnOnce(&mut Window, &mut App)) {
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
fn menu(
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
fn cell_in(window: &mut Window, scope: &'static str, row: usize, col: usize) -> Option<String> {
    window
        .within(scope)
        .try_find(cell_id(row, col))
        .and_then(|cell| cell.label().map(str::to_owned))
}

/// The texts of column `col` of the list inside `scope`, top to bottom.
fn column_in(window: &mut Window, scope: &'static str, col: usize) -> Vec<String> {
    (0..)
        .map_while(|row| cell_in(window, scope, row, col))
        .collect()
}

fn dialect(store: Store) -> Dialect {
    match store {
        Store::Postgres => Dialect::Postgres,
        Store::MariaDb => Dialect::MariaDb,
    }
}

fn quoted(store: Store, name: &str) -> String {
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
fn open_structure(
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

fn section_label(window: &mut Window, section: &'static str) -> String {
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
        assert_eq!(
            section_label(window, "section-used-by"),
            "Used by other tables 0"
        );
        assert_eq!(
            column_in(window, "structure-columns", 0),
            ["id", "parent_id", "code", "note"]
        );
        assert_eq!(
            column_in(window, "structure-columns", 4),
            [
                "Primary key".to_string(),
                format!("FK → {}(id)", parent.name),
                "Indexed".to_string(),
                String::new()
            ]
        );
        assert_eq!(
            cell_in(window, "structure-columns", 2, 5).as_deref(),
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

    // Foreign keys: the rules in plain words, and Open shows the other table.
    step(cx, window, |window, cx| {
        window.click("section-foreign-keys", cx)
    });
    let on_update = match store {
        Store::Postgres => "Block the change",
        Store::MariaDb => "Block the change at once",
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
            Some("Delete these rows too")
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
        label(window, "section-used-by") == "Used by other tables 1"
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
            Some("Delete theirs too")
        );
    })
    .unwrap();
}
