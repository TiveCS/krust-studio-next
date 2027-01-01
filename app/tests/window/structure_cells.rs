//! The popovers of the Columns list (`F14`): a column's type, default, key
//! and foreign key change from its own row. Every test here is live, on
//! scratch tables of its own.

use std::path::Path;

use app::table_browser::TableTabEvent;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, ScrollDelta, SharedString, TestAppContext,
    VisualTestContext, Window, point, px, size, test::TestWindowExt as _,
};
use krust_core::sql::{ColumnDefault, ReferentialAction, TableDetails, TableRef};

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell_id, label},
    structure::{
        COMMENT, DEFAULT, DropTable, FOREIGN_KEY, KEY, NAME, NULLABLE, TYPE, add_index_column,
        apply_review, cell_in, column_in, describe, draft_key, edit, menu, open_add_index,
        open_cell, open_structure, pick, quoted, review_cards, row_of, step, tree_menu,
        type_and_enter,
    },
};

/// Runs `check` on both stores, each as a test of its own.
macro_rules! on_both_stores {
    ($($name:ident => $check:ident),* $(,)?) => {
        mod postgres {
            $(
                #[gpui_kit::test]
                fn $name(cx: &mut gpui_kit::TestAppContext) {
                    if crate::common::live() {
                        super::$check(cx, crate::common::Store::Postgres);
                    }
                }
            )*
        }
        mod mariadb {
            $(
                #[gpui_kit::test]
                fn $name(cx: &mut gpui_kit::TestAppContext) {
                    if crate::common::live() {
                        super::$check(cx, crate::common::Store::MariaDb);
                    }
                }
            )*
        }
    };
}
pub(crate) use on_both_stores;

on_both_stores!(
    type_and_default_are_picked_or_typed => type_and_default,
    the_key_cell_adds_an_index => key_cell,
    an_existing_key_changes_and_goes => change_a_key,
    a_refused_change_leaves_the_key => refuse_a_key,
    a_change_made_elsewhere_stops_the_apply => stop_a_stale_apply,
    the_current_default_changes_nothing => current_default,
    the_key_cell_offers_what_the_column_lacks => key_choices,
    a_check_reads_the_columns_the_table_has => check_before_a_rename,
    a_new_table_takes_keys_and_indexes_from_its_rows => new_table,
    a_view_offers_no_edits => view,
);

/// The options of the open list `list`, top to bottom, as `label` or
/// `label / note`.
fn options(window: &mut Window, list: &str, labels: &[&str]) -> Vec<String> {
    labels
        .iter()
        .filter_map(|label| {
            let option = window.try_find(format!("{list}:{label}"))?;
            Some(match option.description() {
                Some(note) => format!("{label} / {note}"),
                None => label.to_string(),
            })
        })
        .collect()
}

fn highlighted(window: &mut Window, option: &str) -> bool {
    window
        .try_find(option.to_owned())
        .is_some_and(|found| found.selected() == Some(true))
}

fn closed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-popover").is_none());
    })
    .unwrap();
}

fn apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        let error = label(window, "structure-review-error");
        assert_eq!(error, "", "the changes apply");
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
}

fn column<'a>(details: &'a TableDetails, name: &str) -> &'a krust_core::sql::ColumnInfo {
    details
        .columns
        .iter()
        .find(|info| info.column.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn type_and_default(cx: &mut TestAppContext, store: Store) {
    let moment = match store {
        Store::Postgres => "timestamp with time zone",
        Store::MariaDb => "datetime",
    };
    let table = Scratch::create_in(
        store,
        "f14_cells",
        &format!(
            "id integer PRIMARY KEY, code varchar(40) NOT NULL DEFAULT 'A', note varchar(40), \
             qty integer NOT NULL, placed {moment}"
        ),
        "INSERT INTO {table} (id, qty) VALUES (1, 5)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    let (varchar, text) = match store {
        Store::Postgres => ("character varying(40)", "text"),
        Store::MariaDb => ("varchar(40)", "text"),
    };

    // Type: the list starts on the column's own type, and the arrows and
    // Enter pick another.
    let note = row_of(cx, window, "note");
    open_cell(cx, window, note, TYPE);
    step(cx, window, |window, cx| {
        assert_eq!(
            options(window, "structure-type", &[varchar]),
            [format!("{varchar} / Current")]
        );
        assert!(highlighted(window, &format!("structure-type:{varchar}")));
        window.input(text, cx);
    });
    step(cx, window, |window, cx| {
        assert!(highlighted(window, "structure-type:text"));
        assert!(
            window.try_find("structure-type:use").is_none(),
            "a listed type is that option"
        );
        window.press("enter", cx);
    });
    closed(cx, window);

    // A type that is not listed is the first option, as typed.
    let code = row_of(cx, window, "code");
    open_cell(cx, window, code, TYPE);
    step(cx, window, |window, cx| window.input("varchar(77)", cx));
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-type:use"), "Use varchar(77)");
        assert!(highlighted(window, "structure-type:use"));
        // Up goes around to the last option, and Down comes back.
        window.press("up", cx);
        assert!(!highlighted(window, "structure-type:use"));
        window.press("down", cx);
        window.press("enter", cx);
    });
    closed(cx, window);

    // Default: what the type takes, with NULL off on a NOT NULL column.
    let auto = match store {
        Store::Postgres => "IDENTITY",
        Store::MariaDb => "AUTO_INCREMENT",
    };
    let qty = row_of(cx, window, "qty");
    open_cell(cx, window, qty, DEFAULT);
    cx.update_window(window, |_, window, _| {
        let auto = match store {
            Store::Postgres => auto.to_owned(),
            // InnoDB numbers only a column that an index starts with.
            Store::MariaDb => format!("{auto} / Column is not a key"),
        };
        assert_eq!(
            options(
                window,
                "structure-default",
                &[
                    "IDENTITY",
                    "AUTO_INCREMENT",
                    "0",
                    "''",
                    "No default",
                    "NULL"
                ]
            ),
            [&auto, "0", "No default", "NULL / Column is NOT NULL"]
        );
        let null = window.find("structure-default:NULL");
        assert_eq!(null.disabled(), Some(true));
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("structure-default:0", cx)
    });
    closed(cx, window);
    let placed = row_of(cx, window, "placed");
    open_cell(cx, window, placed, DEFAULT);
    step(cx, window, |window, cx| {
        assert!(highlighted(window, "structure-default:CURRENT_TIMESTAMP"));
        window.press("enter", cx);
    });
    open_cell(cx, window, code, DEFAULT);
    step(cx, window, |window, cx| {
        window.click("structure-default:No default", cx)
    });
    let id = row_of(cx, window, "id");
    open_cell(cx, window, id, DEFAULT);
    step(cx, window, |window, cx| {
        window.click(format!("structure-default:{auto}"), cx)
    });
    edit(cx, window, note, DEFAULT, "'it''s'");
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            column_in(window, "structure-columns", DEFAULT),
            [auto, "", "'it''s'", "0", "CURRENT_TIMESTAMP"]
        );
        assert_eq!(label(window, "structure-pending"), "5 changes");
    })
    .unwrap();

    apply(cx, window);
    let details = describe(store, &table.name);
    assert_eq!(
        column(&details, "id").default,
        Some(ColumnDefault::AutoIncrement)
    );
    assert!(
        column(&details, "code").column.db_type.ends_with("(77)"),
        "{details:?}"
    );
    assert_eq!(column(&details, "code").default, None);
    assert_eq!(column(&details, "note").column.db_type, "text");
    // Rows that leave the columns out take the new defaults.
    table.run("INSERT INTO {table} (id, code) VALUES (7, 'x')");
    assert_eq!(
        table.rows("note, qty", "id")[1],
        [Some("it's".to_owned()), Some("0".to_owned())]
    );
    assert!(table.rows("placed", "id")[1][0].is_some());
}

/// An identity is NOT NULL, so picking it on a nullable column says so in
/// the row, and the change applies.
#[gpui_kit::test]
fn picking_identity_makes_the_column_not_null(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let table = Scratch::create_in(store, "f14_ident", "id integer, note text", "");
    table.run("INSERT INTO {table} VALUES (1, 'a')");
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    open_cell(cx, window, 0, DEFAULT);
    step(cx, window, |window, cx| {
        window.click("structure-default:IDENTITY", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", 0, NULLABLE).as_deref(),
            Some("No")
        );
    })
    .unwrap();
    apply(cx, window);
    let details = describe(store, &table.name);
    assert_eq!(
        details.columns[0].default,
        Some(ColumnDefault::AutoIncrement)
    );
}

/// The database's own enums and domains are in the Type list, and Tab puts
/// the highlighted type into the box to change a part of it.
#[gpui_kit::test]
fn the_type_list_has_the_databases_own_types(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    struct DropType(String);
    impl Drop for DropType {
        fn drop(&mut self) {
            let sql = format!("DROP TYPE IF EXISTS {}", self.0);
            let driver = Store::Postgres.driver();
            common::block(async move { driver.execute(&sql).await }).expect("the type goes");
        }
    }
    let name = format!("f14_mood_{}", std::process::id());
    let create = format!("CREATE TYPE {name} AS ENUM ('calm', 'busy')");
    let driver = Store::Postgres.driver();
    let _type = DropType(name.clone());
    common::block(async move { driver.execute(&create).await }).unwrap();
    let table = Scratch::create("f14_named", "id integer PRIMARY KEY, note varchar(40)", "");
    table.run("INSERT INTO {table} VALUES (1, null)");
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), Store::Postgres, &table.name, false).window;
    open_cell(cx, window, 1, TYPE);
    step(cx, window, |window, cx| window.input("f14_mood", cx));
    let option = format!("structure-type:{name}");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(option.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(option.clone(), cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", 1, TYPE),
            Some(name.clone())
        );
    })
    .unwrap();

    open_cell(cx, window, 0, TYPE);
    step(cx, window, |window, cx| window.input("varying(255", cx));
    step(cx, window, |window, cx| window.press("down", cx));
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| {
        assert_eq!(
            window.find("structure-type:search").value(),
            Some("character varying(255)")
        );
        window.press("escape", cx);
    });
    closed(cx, window);
}

fn key_cell(cx: &mut TestAppContext, store: Store) {
    let table = Scratch::create_in(
        store,
        "f14_key",
        "id integer PRIMARY KEY, code varchar(20), region integer, slot integer",
        "INSERT INTO {table} (id, code) VALUES (1, 'a')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    let code = row_of(cx, window, "code");

    open_cell(cx, window, code, KEY);
    step(cx, window, |window, cx| {
        assert_eq!(
            options(
                window,
                "structure-key",
                &["INDEX", "UNIQUE", "Index with more columns…", "PRIMARY KEY"]
            ),
            ["INDEX", "UNIQUE", "Index with more columns…"]
        );
        window.press("enter", cx);
    });
    closed(cx, window);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            column_in(window, "structure-columns", KEY),
            ["PRIMARY KEY", "INDEX", "", ""]
        );
    })
    .unwrap();

    // The other choice takes the drafted index's place, and what the column
    // has is off.
    open_cell(cx, window, code, KEY);
    step(cx, window, |window, cx| {
        assert_eq!(
            options(window, "structure-key", &["INDEX", "UNIQUE"]),
            ["INDEX / Current", "UNIQUE"]
        );
        window.press("enter", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", code, KEY).as_deref(),
            Some("UNIQUE")
        );
        assert_eq!(label(window, "structure-pending"), "1 change");
        assert_eq!(label(window, "section-indexes"), "Indexes 2");
    })
    .unwrap();

    // An index with more columns starts with this one, and shows its columns
    // as numbered chips. Backspace takes the last one out.
    let region = row_of(cx, window, "region");
    open_cell(cx, window, region, KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key:Index with more columns…", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-index-card").is_some()
    });
    let chips = |window: &mut Window| -> Vec<String> {
        (0..4usize)
            .map(|at| label(window, ("structure-index-chip", at)))
            .filter(|chip| !chip.is_empty())
            .collect()
    };
    cx.update_window(window, |_, window, _| {
        assert_eq!(chips(window), ["1 region"]);
        assert!(
            window.try_find("structure-index-columns:region").is_none(),
            "a picked column is not offered again"
        );
    })
    .unwrap();
    add_index_column(cx, window, "id");
    add_index_column(cx, window, "slot");
    step(cx, window, |window, cx| {
        assert_eq!(chips(window), ["1 region", "2 id", "3 slot"]);
        // The first Backspaces belong to the text.
        window.input("co", cx);
        window.press("backspace", cx);
        window.press("backspace", cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(chips(window).len(), 3);
        window.press("backspace", cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(chips(window), ["1 region", "2 id"]);
        window.click(ElementId::from(("structure-index-chip-remove", 0usize)), cx);
    });
    add_index_column(cx, window, "region");
    let name = format!("{}_id_region_idx", table.name);
    step(cx, window, |window, cx| {
        assert_eq!(chips(window), ["1 id", "2 region"]);
        assert_eq!(
            window.find("structure-index-name").value(),
            Some(name.as_str())
        );
        window.click("structure-index-add", cx);
    });
    closed(cx, window);
    // Escape in its name closes it, and nothing more is drafted.
    step(cx, window, |window, cx| window.click("section-indexes", cx));
    open_add_index(cx, window);
    add_index_column(cx, window, "slot");
    step(cx, window, |window, cx| {
        window.click("structure-index-name", cx);
        window.press("escape", cx);
    });
    closed(cx, window);
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "2 changes");
        window.click("section-columns", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            column_in(window, "structure-columns", KEY),
            ["PRIMARY KEY", "UNIQUE", "INDEX", ""]
        );
    })
    .unwrap();

    apply(cx, window);
    let indexes = describe(store, &table.name).indexes;
    let read = |name: &str| {
        let index = indexes.iter().find(|index| index.name == name);
        index.map(|index| (index.columns.join(", "), index.unique))
    };
    assert_eq!(read(&name), Some(("id, region".into(), false)));
    assert_eq!(
        read(&format!("{}_code_key", table.name)),
        Some(("code".into(), true))
    );
    assert_eq!(read(&format!("{}_code_idx", table.name)), None);
}

/// Two parents, and a child whose `parent_id` points at the first one.
fn family(store: Store) -> (Scratch, Scratch, Scratch) {
    let parent = |prefix| {
        Scratch::create_in(
            store,
            prefix,
            "id integer PRIMARY KEY",
            "INSERT INTO {table} (id) VALUES (1)",
        )
    };
    let (old, new) = (parent("f14_old"), parent("f14_new"));
    let child = Scratch::create_in(
        store,
        "f14_child",
        &format!(
            "id integer PRIMARY KEY, parent_id integer, CONSTRAINT {}_fk FOREIGN KEY \
             (parent_id) REFERENCES {} (id) ON DELETE CASCADE",
            old.name,
            quoted(store, &old.name)
        ),
        "INSERT INTO {table} (id, parent_id) VALUES (1, 1)",
    );
    (old, new, child)
}

fn change_a_key(cx: &mut TestAppContext, store: Store) {
    let (old, new, child) = family(store);
    let name = format!("{}_fk", old.name);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &child.name, false).window;
    let row = row_of(cx, window, "parent_id");
    let target = |table: &Scratch| format!("{}.{}.id", store.schema(), table.name);

    // A click on the key opens it as it is, and nothing is pending.
    open_cell(cx, window, row, FOREIGN_KEY);
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-key-target"), target(&old));
        assert_eq!(
            window.find("structure-key-name").value(),
            Some(name.as_str())
        );
        assert_eq!(
            label(window, "structure-key-on-delete"),
            "ON DELETE CASCADE"
        );
        assert!(window.try_find("structure-pending").is_none());
        window.click("structure-key-target", cx);
    });
    // Escape in the search goes back to the key.
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-fk:search").is_some()
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-key-details").is_some());
        window.click("structure-key-target", cx);
    });
    let option = format!("structure-fk:{}", target(&new));
    step(cx, window, |window, cx| window.input(&new.name, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        highlighted(window, &option)
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    pick(
        cx,
        window,
        "structure-key-on-delete",
        "structure-key-rule",
        "SET NULL",
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", row, FOREIGN_KEY),
            Some(format!("{}.id SET NULL", new.name))
        );
    })
    .unwrap();

    // It is one line in the Foreign keys section, and one change.
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| {
        window.click("section-foreign-keys", cx)
    });
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "section-foreign-keys"), "Foreign keys 1");
        assert_eq!(
            column_in(window, "structure-points-to", 2),
            [format!("{} . id", new.name)]
        );
        assert_eq!(column_in(window, "structure-points-to", 3), ["SET NULL"]);
        window.click("section-columns", cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "1 change");
        window.click("structure-review-open", cx)
    });
    step(cx, window, |window, cx| {
        assert_eq!(review_cards(window), [format!("Change foreign key {name}")]);
        window.click(ElementId::from(("structure-review-undo", 0usize)), cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(review_cards(window), [""; 0]);
        window.click("structure-review-cancel", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", row, FOREIGN_KEY),
            Some(format!("{}.id CASCADE", old.name))
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.click("undo-step", cx));

    apply(cx, window);
    let [key] = describe(store, &child.name)
        .foreign_keys
        .try_into()
        .unwrap();
    assert_eq!(key.name, name, "the key keeps its name");
    assert_eq!(key.referenced_table.name, new.name);
    assert_eq!(key.on_delete, ReferentialAction::SetNull);

    // A new name, and then the old one again: nothing is left to change.
    let rename = |cx: &mut TestAppContext, to: &str| {
        step(cx, window, |window, cx| {
            window.click("structure-key-name", cx);
            window.press("ctrl-a", cx);
            window.input(to, cx);
            window.press("enter", cx);
        });
    };
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell_in(window, "structure-columns", row, FOREIGN_KEY)
            == Some(format!("{}.id SET NULL", new.name))
    });
    open_cell(cx, window, row, FOREIGN_KEY);
    rename(cx, "f14_other_name");
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-pending"), "1 change");
    })
    .unwrap();
    rename(cx, &name);
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-pending").is_none());
        window.click("structure-key-remove", cx);
    });
    closed(cx, window);
    step(cx, window, |window, cx| {
        assert_eq!(
            cell_in(window, "structure-columns", row, FOREIGN_KEY).as_deref(),
            Some("")
        );
        window.click("structure-review-open", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(review_cards(window), [format!("Delete foreign key {name}")]);
    })
    .unwrap();
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
    });
    assert!(describe(store, &child.name).foreign_keys.is_empty());
}

/// Points the key in `row` at `table`, from its popover.
fn retarget(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    store: Store,
    row: usize,
    table: &Scratch,
) {
    open_cell(cx, window, row, FOREIGN_KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key-target", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-fk:search").is_some()
    });
    let option = format!("structure-fk:{}.{}.id", store.schema(), table.name);
    step(cx, window, |window, cx| window.input(&table.name, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        highlighted(window, &option)
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    step(cx, window, |window, cx| window.press("escape", cx));
    closed(cx, window);
}

/// The server refuses the changed key without a transaction around it. The
/// table keeps the key it had, and the change waits for another Apply.
fn refuse_a_key(cx: &mut TestAppContext, store: Store) {
    let (old, new, child) = family(store);
    old.run("INSERT INTO {table} (id) VALUES (2)");
    child.run("INSERT INTO {table} (id, parent_id) VALUES (2, 2)");
    let before = describe(store, &child.name);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &child.name, false).window;
    let row = row_of(cx, window, "parent_id");
    retarget(cx, window, store, row, &new);
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    if store == Store::Postgres {
        step(cx, window, |window, cx| {
            window.click("structure-review-transaction", cx)
        });
    }
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review-error").is_some()
    });
    let cards = [format!(
        "Change foreign key {}",
        before.foreign_keys[0].name
    )];
    cx.update_window(window, |_, window, _| {
        let error = label(window, "structure-review-error");
        assert!(error.starts_with("Nothing was changed. "), "{error}");
        assert_eq!(review_cards(window), cards);
    })
    .unwrap();
    assert_eq!(
        describe(store, &child.name).foreign_keys,
        before.foreign_keys
    );

    new.run("INSERT INTO {table} (id) VALUES (2)");
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let [key] = describe(store, &child.name)
        .foreign_keys
        .try_into()
        .unwrap();
    assert_eq!(key.name, before.foreign_keys[0].name);
    assert_eq!(key.referenced_table.name, new.name);
}

/// Someone changes a column and the key after the structure was read. Apply
/// runs nothing then, and shows the drafts over what the table has now. The
/// next one keeps both changes. Without it, the drafted key, and on MariaDB
/// the drafted column, took back what the other session did.
fn stop_a_stale_apply(cx: &mut TestAppContext, store: Store) {
    let (old, new, child) = family(store);
    let name = format!("{}_fk", old.name);
    child.run("ALTER TABLE {table} ADD COLUMN note varchar(20)");
    child.run("ALTER TABLE {table} ADD COLUMN gone integer");
    child.run("UPDATE {table} SET note = 'a'");
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &child.name, false).window;
    let (row, note) = (row_of(cx, window, "parent_id"), row_of(cx, window, "note"));
    edit(cx, window, note, COMMENT, "mine");
    let gone = row_of(cx, window, "gone");
    edit(cx, window, gone, COMMENT, "mine too");
    open_cell(cx, window, row, FOREIGN_KEY);
    pick(
        cx,
        window,
        "structure-key-on-update",
        "structure-key-rule",
        "CASCADE",
    );
    step(cx, window, |window, cx| window.press("escape", cx));

    let (drop, retype) = match store {
        Store::Postgres => ("CONSTRAINT", "ALTER COLUMN note TYPE varchar(200)"),
        Store::MariaDb => (
            "FOREIGN KEY",
            "MODIFY note varchar(200) NOT NULL DEFAULT 'q'",
        ),
    };
    child.run(&format!("ALTER TABLE {{table}} DROP {drop} {name}"));
    child.run(&format!(
        "ALTER TABLE {{table}} ADD CONSTRAINT {name} FOREIGN KEY (parent_id) REFERENCES {} (id) \
         ON DELETE SET NULL",
        quoted(store, &new.name)
    ));
    child.run(&format!("ALTER TABLE {{table}} {retype}, DROP COLUMN gone"));
    let theirs = describe(store, &child.name);

    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(review_cards(window).len(), 3);
    })
    .unwrap();
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-review-error"),
            "Nothing was changed. The table changed on the server after it was read. Review \
             the changes and apply again."
        );
        assert_eq!(
            review_cards(window),
            [
                "Change column note".to_owned(),
                format!("Change foreign key {name}")
            ],
            "the deleted column has nothing to change"
        );
    })
    .unwrap();
    assert_eq!(describe(store, &child.name), theirs, "nothing ran");

    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let mut both = theirs.clone();
    both.columns[2].comment = Some("mine".into());
    both.foreign_keys[0].on_update = ReferentialAction::Cascade;
    let after = describe(store, &child.name);
    assert_eq!(after.columns, both.columns);
    assert_eq!(after.foreign_keys, both.foreign_keys);
}

/// MariaDB takes the new key and then cannot give it its name back: an index
/// over the start of the column has that name, and no key can use it. Review
/// SQL says what the key is called, and one more Apply names it.
#[gpui_kit::test]
fn a_key_without_its_name_gets_it_on_the_next_apply(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::MariaDb;
    let parent = Scratch::create_in(
        store,
        "f14_up",
        "id varchar(20) PRIMARY KEY",
        "INSERT INTO {table} VALUES ('a')",
    );
    // The server names this key after the table and its index after the
    // column.
    let child = Scratch::create_in(
        store,
        "f14_ibfk",
        &format!(
            "id integer PRIMARY KEY, parent_id varchar(20), \
             FOREIGN KEY (parent_id) REFERENCES {} (id)",
            quoted(store, &parent.name)
        ),
        "INSERT INTO {table} VALUES (1, 'a')",
    );
    let [read] = describe(store, &child.name)
        .foreign_keys
        .try_into()
        .unwrap();
    let temporary = krust_core::sql::ddl::temporary_key_name(&read.name);
    let index = quoted(store, &read.name);
    let index = index.rsplit_once('.').unwrap().1;
    child.run(&format!("CREATE INDEX {index} ON {{table}} (parent_id(5))"));
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &child.name, false).window;
    let row = row_of(cx, window, "parent_id");
    open_cell(cx, window, row, FOREIGN_KEY);
    pick(
        cx,
        window,
        "structure-key-on-delete",
        "structure-key-rule",
        "SET NULL",
    );
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        review_cards(window) == [format!("Change foreign key {temporary}")]
    });
    cx.update_window(window, |_, window, _| {
        let error = label(window, "structure-review-error");
        let says = format!(
            "Foreign key {} is changed, but its name is {temporary} now. Apply again to rename it. ",
            read.name
        );
        assert!(error.starts_with(&says), "{error}");
    })
    .unwrap();
    let key = |name: &str| krust_core::sql::ForeignKey {
        name: name.to_owned(),
        on_delete: ReferentialAction::SetNull,
        ..read.clone()
    };
    assert_eq!(
        describe(store, &child.name).foreign_keys,
        [key(&temporary)],
        "the table still has a key"
    );

    child.run(&format!("DROP INDEX {index} ON {{table}}"));
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    assert_eq!(describe(store, &child.name).foreign_keys, [key(&read.name)]);
}

/// A key of several columns is not drafted while no column of ours fits one
/// of theirs, and closing the popover then leaves nothing behind.
#[gpui_kit::test]
fn a_composite_key_waits_for_every_column(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let depots = Scratch::create(
        "f14_depot",
        "id integer, region integer, PRIMARY KEY (id, region)",
        "INSERT INTO {table} VALUES (1, 10)",
    );
    let table = Scratch::create(
        "f14_wait",
        "id integer PRIMARY KEY, depot_id integer, area integer",
        "INSERT INTO {table} VALUES (1, 1, 10)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    draft_key(cx, window, store, "depot_id", &depots.name, "(id, region)");
    let ours = || ElementId::from(("structure-key-ours", 1usize));
    step(cx, window, |window, cx| {
        assert_eq!(label(window, ours()), "Pick a column");
        assert!(window.try_find("structure-pending").is_none());
        assert!(
            window.try_find("structure-key-on-delete").is_none(),
            "there is no key to set a rule on"
        );
        window.press("escape", cx);
    });
    closed(cx, window);

    draft_key(cx, window, store, "depot_id", &depots.name, "(id, region)");
    pick(cx, window, ours(), "structure-key-column", "area");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "structure-key-check-result")
            == format!("Every row has a match in {}", depots.name)
    });
    // The two of theirs swap when one takes the other's place.
    pick(
        cx,
        window,
        ("structure-key-theirs", 1usize),
        "structure-key-column",
        "id",
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-key-target"),
            format!("public.{}.region", depots.name)
        );
        assert_eq!(label(window, "structure-pending"), "1 change");
    })
    .unwrap();
    pick(
        cx,
        window,
        ("structure-key-theirs", 1usize),
        "structure-key-column",
        "region",
    );
    apply(cx, window);
    let [key] = describe(store, &table.name)
        .foreign_keys
        .try_into()
        .unwrap();
    let pairs: Vec<(&str, &str)> = key
        .columns
        .iter()
        .map(|pair| (pair.column.as_str(), pair.referenced_column.as_str()))
        .collect();
    assert_eq!(pairs, [("depot_id", "id"), ("area", "region")]);
}

fn new_table(cx: &mut TestAppContext, store: Store) {
    let zones = Scratch::create_in(
        store,
        "f14_nzone",
        "id bigint PRIMARY KEY",
        "INSERT INTO {table} (id) VALUES (1)",
    );
    let name = format!("{}_new", zones.name);
    let _drop = DropTable(store, name.clone());
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &zones.name, false).window;
    tree_menu(
        cx,
        window,
        format!("schema:{}", store.schema()),
        "New table",
    );
    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    type_and_enter(cx, window, "zone_id");
    let row = row_of(cx, window, "zone_id");
    edit(cx, window, row, TYPE, "bigint");
    draft_key(cx, window, store, "zone_id", &zones.name, "id");
    step(cx, window, |window, cx| {
        assert_eq!(
            window.find("structure-key-name").value(),
            Some("zone_id_fkey"),
            "the table has no name yet"
        );
        assert!(
            window.try_find("structure-key-check-result").is_none(),
            "there are no rows to count"
        );
        window.press("escape", cx);
    });
    open_cell(cx, window, row, KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key:INDEX", cx)
    });
    step(cx, window, |window, cx| {
        window.click("structure-table-name", cx);
        window.input(&name, cx);
    });
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            review_cards(window),
            [
                format!("Create table {name}"),
                format!("Add index {name}_zone_id_idx"),
                format!("Add foreign key zone_id  →  {} . id", zones.name),
            ]
        );
    })
    .unwrap();
    apply_review(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        assert_eq!(label(window, "structure-review-error"), "");
        window.try_find("structure-review").is_none()
            && window.try_find("structure-table-name").is_none()
    });
    let details = describe(store, &name);
    let [key] = details.foreign_keys.as_slice() else {
        panic!("one key: {:?}", details.foreign_keys);
    };
    assert_eq!(key.name, format!("{name}_zone_id_fkey"));
    assert_eq!(key.referenced_table.name, zones.name);
}

/// Drops the view when the test ends, before its table.
struct DropView(Store, String);

impl Drop for DropView {
    fn drop(&mut self) {
        let sql = format!("DROP VIEW IF EXISTS {}", quoted(self.0, &self.1));
        let driver = self.0.driver();
        common::block(async move { driver.execute(&sql).await }).expect("the view goes");
    }
}

fn view(cx: &mut TestAppContext, store: Store) {
    let table = Scratch::create_in(
        store,
        "f14_vtable",
        "id integer PRIMARY KEY, note varchar(20)",
        "INSERT INTO {table} VALUES (1, 'a')",
    );
    let name = format!("{}_v", table.name);
    let _view = DropView(store, name.clone());
    table.run(&format!(
        "CREATE VIEW {} AS SELECT id, note FROM {{table}}",
        quoted(store, &name)
    ));
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_view(cx, dir.path(), store, &table.name, &name);
    let window = fixture.window;
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-add-column").is_none());
        for col in [TYPE, DEFAULT, KEY, FOREIGN_KEY] {
            window
                .within("structure-columns")
                .click(cell_id(1, col), cx);
        }
        window
            .within("structure-columns")
            .double_click(cell_id(1, NULLABLE), cx);
    });
    closed(cx, window);
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-pending").is_none());
        window.click("section-indexes", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-add-index").is_none());
    })
    .unwrap();
}

/// Opens view `name` from quick open and switches it to Structure.
fn open_view(
    cx: &mut TestAppContext,
    dir: &Path,
    store: Store,
    table: &str,
    name: &str,
) -> Fixture {
    let fixture = common::open_table_fixture(cx, dir, store, table, false);
    let window = fixture.window;
    let quick_open = if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-p"
    };
    step(cx, window, |window, cx| window.press(quick_open, cx));
    step(cx, window, |window, cx| window.input(name, cx));
    step(cx, window, |window, cx| window.press("enter", cx));
    common::settle(cx, window, LIVE_WAIT, |_, cx| {
        let shown = fixture.shell.read(cx).breadcrumb(cx);
        shown.last() == Some(&SharedString::from(format!("{}.{name}", store.schema())))
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("view-structure").is_some()
    });
    step(cx, window, |window, cx| window.click("view-structure", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell_in(window, "structure-columns", 1, NAME).as_deref() == Some("note")
    });
    fixture
}

/// The keyboard reaches every popover from the list and comes back to it.
#[gpui_kit::test]
fn the_keyboard_opens_uses_and_leaves_the_popovers(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (old, _new, child) = family(Store::Postgres);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), Store::Postgres, &child.name, false).window;
    let press = |cx: &mut TestAppContext, keys: &[&str]| {
        for key in keys {
            step(cx, window, |window, cx| window.press(key, cx));
        }
    };
    // From a cell of `id`, Down and Enter open the next row's type.
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .click(cell_id(0, NAME), cx)
    });
    press(cx, &["down", "right", "enter"]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-type").is_some()
    });
    // Escape gives the keyboard back to the same cell of the list.
    press(cx, &["escape"]);
    closed(cx, window);
    press(cx, &["right", "right", "right", "right", "enter"]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-details").is_some()
    });
    // Down goes through the controls, and Enter opens the third one's list.
    press(cx, &["down", "down", "down", "enter"]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        highlighted(window, "structure-key-rule:CASCADE")
    });
    press(cx, &["up", "enter"]);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-key-on-delete"),
            "ON DELETE RESTRICT"
        );
        assert!(window.try_find("structure-key-menu").is_none());
    })
    .unwrap();
    press(cx, &["escape", "f2"]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-details").is_some()
    });
    press(cx, &["escape"]);
    closed(cx, window);
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            cell_in(window, "structure-columns", 1, FOREIGN_KEY),
            Some(format!("{}.id RESTRICT", old.name))
        );
    })
    .unwrap();
}

/// In the smallest window, the popover of the lowest cell on screen, at the
/// right edge, is whole and leaves its cell in view.
#[gpui_kit::test]
fn a_popover_fits_beside_the_lowest_cell(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let columns: Vec<String> = (2..=40).map(|n| format!("c{n} integer")).collect();
    let table = Scratch::create(
        "f14_wide",
        &format!("id integer PRIMARY KEY, {}", columns.join(", ")),
        "INSERT INTO {table} (id) VALUES (1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    let screen = size(px(960.), px(600.));
    VisualTestContext::from_window(window, cx).simulate_resize(screen);
    cx.run_until_parked();
    let row = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let rows = column_in(window, "structure-columns", NAME).len();
            let status = px(600. - 24.);
            (0..rows)
                .rev()
                .find(|row| {
                    let cell = window.within("structure-columns").find(cell_id(*row, NAME));
                    cell.bounds().bottom() <= status
                })
                .unwrap()
        })
        .unwrap();
    assert!(row < 30, "the list scrolls: {row}");
    let fits =
        |window: &mut Window, id: &'static str, anchor: gpui_kit::Bounds<gpui_kit::Pixels>| {
            let popover = window.find(id).bounds();
            assert!(
                popover.left() >= px(0.)
                    && popover.top() >= px(0.)
                    && popover.right() <= screen.width
                    && popover.bottom() <= screen.height,
                "{id} at {popover:?} is outside the window"
            );
            assert!(
                popover.bottom() <= anchor.top() || popover.top() >= anchor.bottom(),
                "{id} at {popover:?} covers {anchor:?}"
            );
        };
    for (col, list) in [
        (TYPE, "structure-type"),
        (DEFAULT, "structure-default"),
        (KEY, "structure-key"),
        (FOREIGN_KEY, "structure-fk"),
    ] {
        // Key and Foreign key are past the right edge of a pane this small.
        if col == KEY {
            step(cx, window, |window, cx| {
                let right = ScrollDelta::Pixels(point(px(-300.), px(0.)));
                window
                    .within("structure-columns")
                    .scroll(cell_id(row, DEFAULT), right, cx);
            });
        }
        cx.update_window(window, |_, window, cx| {
            window
                .within("structure-columns")
                .click(cell_id(row, col), cx);
        })
        .unwrap();
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find(list).is_some()
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let cell = window
                .within("structure-columns")
                .find(cell_id(row, col))
                .bounds();
            fits(window, "structure-popover", cell);
        })
        .unwrap();
        step(cx, window, |window, cx| window.press("escape", cx));
        closed(cx, window);
    }

    // From the middle of the window neither side has room for every row, so
    // the list scrolls to the last option instead of running out of it.
    step(cx, window, |window, cx| {
        let left = ScrollDelta::Pixels(point(px(300.), px(0.)));
        window
            .within("structure-columns")
            .scroll(cell_id(row, KEY), left, cx);
    });
    let middle = cx
        .update_window(window, |_, window, _| {
            (0..row)
                .find(|row| {
                    let cell = window.within("structure-columns").find(cell_id(*row, NAME));
                    cell.bounds().bottom() > screen.height / 2.
                })
                .unwrap()
        })
        .unwrap();
    open_cell(cx, window, middle, TYPE);
    step(cx, window, |window, cx| window.press("up", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        highlighted(window, "structure-type:pg_lsn")
    });
    cx.update_window(window, |_, window, _| {
        let popover = window.find("structure-popover").bounds();
        let last = window.find("structure-type:pg_lsn").bounds();
        assert!(
            last.top() >= popover.top() && last.bottom() <= popover.bottom(),
            "{last:?} is not in {popover:?}"
        );
    })
    .unwrap();
    step(cx, window, |window, cx| window.press("escape", cx));

    // The key's own popover, and the tallest list it opens.
    let ours = format!("c{}", row + 1);
    let target = format!("structure-fk:public.{}.id", table.name);
    assert_eq!(
        cx.update_window(window, |_, window, _| {
            label(window, ("structure-row", row))
        })
        .unwrap()
        .split(',')
        .next(),
        Some(ours.as_str())
    );
    step(cx, window, |window, cx| {
        let right = ScrollDelta::Pixels(point(px(-300.), px(0.)));
        window
            .within("structure-columns")
            .scroll(cell_id(row, NAME), right, cx);
    });
    open_cell(cx, window, row, FOREIGN_KEY);
    step(cx, window, |window, cx| window.input(&table.name, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        highlighted(window, &target)
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    step(cx, window, |window, cx| {
        window.click("structure-key-on-update", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-menu").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let cell = window
            .within("structure-columns")
            .find(cell_id(row, FOREIGN_KEY))
            .bounds();
        fits(window, "structure-popover", cell);
        let control = window.find("structure-key-on-update").bounds();
        fits(window, "structure-key-menu", control);
    })
    .unwrap();
}

/// A press outside closes the popover, a second press on its cell keeps it,
/// and a press in the list of a control closes neither.
#[gpui_kit::test]
fn presses_close_the_popover_only_from_outside(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (_old, _new, child) = family(Store::Postgres);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), Store::Postgres, &child.name, false).window;
    // The habit of a double click opens it once.
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .double_click(cell_id(1, TYPE), cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-type").is_some()
    });
    step(cx, window, |window, cx| window.input("tex", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-type:search").value(),
            Some("tex"),
            "the search box has the keyboard"
        );
    })
    .unwrap();
    // One more press on the cell keeps the popover as it is.
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .click(cell_id(1, TYPE), cx)
    });
    step(cx, window, |window, cx| window.input("t", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("structure-type:search").value(), Some("text"));
    })
    .unwrap();
    // A press on another cell closes this one and opens that one.
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .click(cell_id(0, KEY), cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key").is_some() && window.try_find("structure-type").is_none()
    });
    step(cx, window, |window, cx| window.press("escape", cx));

    open_cell(cx, window, 1, FOREIGN_KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key-on-delete", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-menu").is_some()
    });
    // A press beside the list closes the list alone.
    step(cx, window, |window, cx| {
        window.click("structure-filter", cx)
    });
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-key-menu").is_none());
        assert!(window.try_find("structure-key-details").is_some());
        window.click("structure-filter", cx);
    });
    closed(cx, window);
}

/// A column in two keys asks which one to open.
#[gpui_kit::test]
fn a_column_in_two_keys_asks_which(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let tenants = Scratch::create(
        "f14_tenant",
        "id integer PRIMARY KEY",
        "INSERT INTO {table} VALUES (1)",
    );
    let sites = Scratch::create(
        "f14_site",
        "tenant_id integer, id integer, PRIMARY KEY (tenant_id, id)",
        "INSERT INTO {table} VALUES (1, 1)",
    );
    let table = Scratch::create(
        "f14_two",
        &format!(
            "id integer PRIMARY KEY, tenant_id integer REFERENCES {} (id), site_id integer, \
             FOREIGN KEY (tenant_id, site_id) REFERENCES {} (tenant_id, id)",
            quoted(store, &tenants.name),
            quoted(store, &sites.name)
        ),
        "INSERT INTO {table} VALUES (1, 1, 1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    cx.update_window(window, |_, window, _| {
        let shown = cell_in(window, "structure-columns", 1, FOREIGN_KEY).unwrap();
        assert!(
            shown.contains(&format!("{}.id", tenants.name))
                && shown.contains(&format!("{}.tenant_id", sites.name)),
            "{shown}"
        );
    })
    .unwrap();
    open_cell(cx, window, 1, FOREIGN_KEY);
    step(cx, window, |window, cx| {
        window.click(format!("structure-keys:{}.(tenant_id, id)", sites.name), cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-details").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "structure-key-target"),
            format!("public.{}.tenant_id", sites.name)
        );
        assert_eq!(label(window, ("structure-key-ours", 1usize)), "site_id");
    })
    .unwrap();
}

/// A deleted column offers nothing, and a comment still edits in place.
#[gpui_kit::test]
fn a_deleted_column_opens_no_popover(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (_old, _new, child) = family(Store::Postgres);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), Store::Postgres, &child.name, false).window;
    menu(
        cx,
        window,
        "structure-columns",
        cell_id(1, NAME),
        "Delete column",
    );
    step(cx, window, |window, cx| {
        for col in [TYPE, FOREIGN_KEY] {
            window
                .within("structure-columns")
                .click(cell_id(1, col), cx);
        }
    });
    closed(cx, window);
    edit(cx, window, 0, COMMENT, "The key");
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-pending"), "2 changes");
    })
    .unwrap();
}

/// Enter on the default marked "Current" drafts nothing, whatever the catalog
/// calls it.
fn current_default(cx: &mut TestAppContext, store: Store) {
    let table = Scratch::create_in(
        store,
        "f14_current",
        "id integer PRIMARY KEY, qty integer DEFAULT 0, note varchar(9) DEFAULT '', \
         placed timestamp DEFAULT CURRENT_TIMESTAMP",
        "INSERT INTO {table} (id) VALUES (1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    for name in ["qty", "note", "placed"] {
        let row = row_of(cx, window, name);
        open_cell(cx, window, row, DEFAULT);
        step(cx, window, |window, cx| window.press("enter", cx));
        closed(cx, window);
        cx.update_window(window, |_, window, _| {
            assert_eq!(label(window, "structure-pending"), "", "{name}");
        })
        .unwrap();
    }
}

/// "Current" stands beside an index over this column alone. An index that a
/// stronger key hides still marks the row, and a second index over the same
/// columns gets a name of its own.
fn key_choices(cx: &mut TestAppContext, store: Store) {
    let table = Scratch::create_in(
        store,
        "f14_choices",
        "id integer PRIMARY KEY, a integer, b integer",
        "INSERT INTO {table} VALUES (1, 1, 1)",
    );
    let pair = format!("{}_a_b_idx", table.name);
    table.run(&format!("CREATE INDEX {pair} ON {{table}} (a, b)"));
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    let row = row_of(cx, window, "b");
    open_cell(cx, window, row, KEY);
    step(cx, window, |window, cx| {
        assert_eq!(
            options(window, "structure-key", &["INDEX", "UNIQUE"]),
            ["INDEX", "UNIQUE"]
        );
        window.click("structure-key:INDEX", cx);
    });
    open_cell(cx, window, row, KEY);
    step(cx, window, |window, cx| {
        assert_eq!(
            options(window, "structure-key", &["INDEX", "UNIQUE"]),
            ["INDEX / Current", "UNIQUE"]
        );
        window.press("escape", cx);
    });
    let id = row_of(cx, window, "id");
    open_cell(cx, window, id, KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key:INDEX", cx)
    });
    step(cx, window, |window, cx| {
        window.click("structure-changed", cx)
    });
    step(cx, window, |window, cx| {
        assert_eq!(column_in(window, "structure-columns", NAME), ["id", "b"]);
        window.click("section-indexes", cx);
    });
    open_add_index(cx, window);
    add_index_column(cx, window, "a");
    add_index_column(cx, window, "b");
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-index-name").value(),
            Some(format!("{pair}_2").as_str())
        );
    })
    .unwrap();
}

/// The rows without a match are counted, and listed, by the names the table
/// has now, not the ones the draft gives it. A key that keeps its ends has
/// nothing to count.
fn check_before_a_rename(cx: &mut TestAppContext, store: Store) {
    let (old, new, child) = family(store);
    child.run("ALTER TABLE {table} ADD COLUMN second integer");
    child.run("UPDATE {table} SET second = 7");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &child.name, false);
    let window = fixture.window;
    let row = row_of(cx, window, "parent_id");
    open_cell(cx, window, row, FOREIGN_KEY);
    pick(
        cx,
        window,
        "structure-key-on-delete",
        "structure-key-rule",
        "RESTRICT",
    );
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "1 change");
        assert!(
            window.try_find("structure-key-check-result").is_none(),
            "the server knows that these rows match"
        );
        window.press("escape", cx);
    });

    draft_key(cx, window, store, "second", &new.name, "id");
    let one = format!("1 row has no match in {}", new.name);
    let counted = |cx: &mut TestAppContext| {
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            label(window, "structure-key-check-result") == one
        });
    };
    counted(cx);
    step(cx, window, |window, cx| window.press("escape", cx));
    let row = row_of(cx, window, "second");
    edit(cx, window, row, NAME, "other_id");
    open_cell(cx, window, row, FOREIGN_KEY);
    counted(cx);
    // Another table is counted again, with the same column.
    let target = format!("structure-fk:{}.{}.id", store.schema(), old.name);
    step(cx, window, |window, cx| {
        window.click("structure-key-target", cx)
    });
    step(cx, window, |window, cx| window.input(&old.name, cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        highlighted(window, &target)
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "structure-key-check-result") == format!("1 row has no match in {}", old.name)
    });
    step(cx, window, |window, cx| {
        window.click("structure-key-show-rows", cx)
    });
    let editor = cx
        .read(|cx| fixture.shell.read(cx).active_sql_editor())
        .expect("a query tab opened");
    let sql = cx.read(|cx| editor.read(cx).editor().read(cx).text().to_string());
    assert!(
        sql.contains("second") && !sql.contains("other_id"),
        "the server has no other_id yet: {sql}"
    );
}

/// A new pair takes the column that the key's only pair points at. That pair
/// waits for another one, and the key stays as it was until then.
#[gpui_kit::test]
fn a_pair_that_loses_its_column_stays_in_the_key(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let depots = Scratch::create(
        "f14_pairs",
        "id integer PRIMARY KEY, region integer, UNIQUE (id, region)",
        "INSERT INTO {table} VALUES (1, 1)",
    );
    let table = Scratch::create(
        "f14_taken",
        &format!(
            "id integer PRIMARY KEY, a integer REFERENCES {} (id), b integer",
            quoted(store, &depots.name)
        ),
        "INSERT INTO {table} VALUES (1, 1, 1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &table.name, false).window;
    open_cell(cx, window, 1, FOREIGN_KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key-add-pair", cx)
    });
    // The pick of `b` asks for its other end at once.
    for column in ["b", "id"] {
        let option = format!("structure-key-column:{column}");
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find(option.clone()).is_some()
        });
        step(cx, window, |window, cx| window.click(option.clone(), cx));
    }
    let theirs = |at: usize| ElementId::from(("structure-key-theirs", at));
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, theirs(0)), "Pick a column");
        assert_eq!(label(window, theirs(1)), "id");
        assert_eq!(label(window, "structure-pending"), "", "the key is whole");
        assert_eq!(
            cell_in(window, "structure-columns", 1, FOREIGN_KEY),
            Some(format!("{}.id NO ACTION", depots.name))
        );
    })
    .unwrap();
    pick(cx, window, theirs(0), "structure-key-column", "region");
    apply(cx, window);
    let [key] = describe(store, &table.name)
        .foreign_keys
        .try_into()
        .unwrap();
    let pairs: Vec<(&str, &str)> = key
        .columns
        .iter()
        .map(|pair| (pair.column.as_str(), pair.referenced_column.as_str()))
        .collect();
    assert_eq!(pairs, [("a", "region"), ("b", "id")]);
}

/// Tab stays in a popover that is one list, and in the list of a control.
/// Ctrl+F closes the popover and goes to the filter.
#[gpui_kit::test]
fn tab_stays_in_a_list_and_ctrl_f_closes_it(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let (_old, new, child) = family(store);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &child.name, false).window;
    let press = |cx: &mut TestAppContext, keys: &[&str]| {
        for key in keys {
            step(cx, window, |window, cx| window.press(key, cx));
        }
    };
    let id = row_of(cx, window, "id");
    for (col, back) in [
        (FOREIGN_KEY, "tab"),
        (FOREIGN_KEY, "shift-tab"),
        (KEY, "tab"),
        (TYPE, "shift-tab"),
    ] {
        open_cell(cx, window, id, col);
        press(cx, &[back, "down", "escape"]);
        closed(cx, window);
    }
    open_cell(cx, window, id, FOREIGN_KEY);
    press(cx, &["tab"]);
    step(cx, window, |window, cx| window.input(&new.name, cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-fk:search").value(),
            Some(new.name.as_str())
        );
    })
    .unwrap();
    press(cx, &["escape"]);

    let row = row_of(cx, window, "parent_id");
    open_cell(cx, window, row, FOREIGN_KEY);
    step(cx, window, |window, cx| {
        window.click("structure-key-on-update", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-key-menu").is_some()
    });
    press(cx, &["tab", "escape"]);
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-key-menu").is_none());
        assert!(window.try_find("structure-key-details").is_some());
    })
    .unwrap();

    let find = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    press(cx, &[find]);
    closed(cx, window);
    step(cx, window, |window, cx| window.input("parent", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("structure-filter").value(), Some("parent"));
    })
    .unwrap();
}

/// A typed constraint name is kept on the way to the search, and Escape
/// takes it back, as in Name and Comment.
#[gpui_kit::test]
fn a_typed_key_name_is_kept_unless_escape_takes_it_back(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let (old, _new, child) = family(store);
    let read = format!("{}_fk", old.name);
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), store, &child.name, false).window;
    open_cell(cx, window, 1, FOREIGN_KEY);
    let type_name = |cx: &mut TestAppContext, name: &str| {
        step(cx, window, |window, cx| {
            window.click("structure-key-name", cx);
            window.press("ctrl-a", cx);
            window.input(name, cx);
        });
    };
    type_name(cx, "wrong_name");
    step(cx, window, |window, cx| window.press("escape", cx));
    closed(cx, window);
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "structure-pending"), "");
    })
    .unwrap();

    open_cell(cx, window, 1, FOREIGN_KEY);
    step(cx, window, |window, _| {
        assert_eq!(
            window.find("structure-key-name").value(),
            Some(read.as_str())
        );
    });
    type_name(cx, "f14_right_name");
    step(cx, window, |window, cx| {
        window.click("structure-key-target", cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-fk:search").is_some()
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("structure-key-name").value(),
            Some("f14_right_name")
        );
        assert_eq!(label(window, "structure-pending"), "1 change");
    })
    .unwrap();
}

/// The table's structure is read again under an open search: it reads its
/// tables again too. While the draft is applied it cannot change, so no
/// popover opens.
#[gpui_kit::test]
fn a_popover_survives_a_read_and_does_not_open_during_an_apply(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let store = Store::Postgres;
    let (_old, new, child) = family(store);
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_structure(cx, dir.path(), store, &child.name, false);
    let window = fixture.window;
    open_cell(cx, window, 0, FOREIGN_KEY);
    step(cx, window, |window, cx| window.input(&new.name, cx));
    let option = format!("structure-fk:public.{}.id", new.name);
    let listed = |cx: &mut TestAppContext| {
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find(option.clone()).is_some()
        });
    };
    listed(cx);
    let browser = cx
        .read(|cx| fixture.shell.read(cx).active_table_browser())
        .expect("the table's tab");
    let table = TableRef::new("public", &child.name);
    browser.update(cx, |_, cx| {
        cx.emit(TableTabEvent::StructureChanged(table.clone()))
    });
    cx.run_until_parked();
    listed(cx);
    step(cx, window, |window, cx| window.press("escape", cx));

    // Another session holds the table, so the apply waits.
    let holder = store.driver();
    let read = format!("SELECT * FROM {}", quoted(store, &child.name));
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
    step(cx, window, |window, cx| window.press("escape", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
    });
    let extra = row_of(cx, window, "extra");
    step(cx, window, |window, cx| {
        window
            .within("structure-columns")
            .click(cell_id(extra, TYPE), cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-popover").is_none());
        assert_eq!(
            label(window, "structure-error"),
            "The draft did not change: an apply of it still ran."
        );
    })
    .unwrap();
    common::block(async move { holder.execute("ROLLBACK").await }).unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, cx| {
        window.try_find("structure-pending").is_none() && browser.read(cx).applying(cx).is_none()
    });
    open_cell(cx, window, extra, TYPE);
    let details = describe(store, &child.name);
    assert_eq!(column(&details, "extra").column.db_type, "text");
}
