//! The peek and the picker of foreign key cells against the dev databases,
//! driven through the real window. Every test is live and works on tables
//! of its own. The `mariadb_` tests run a check on MariaDB.

use std::{path::Path, sync::Arc, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, TestAppContext, Window, point, px,
    test::TestWindowExt as _,
};

use krust_core::{
    model::{Secret, SqlConfig},
    sql::{SqlDriver, mariadb::MariaDbDriver},
};

use crate::common::{self, LIVE_WAIT, Scratch, Store, block, cell, cell_id, label, live, settle};

/// Runs a check on both stores, each as a test of its own.
macro_rules! on_both_stores {
    ($($postgres:ident, $mariadb:ident => $check:ident;)*) => {
        $(
            #[gpui_kit::test]
            fn $postgres(cx: &mut TestAppContext) {
                if live() {
                    $check(cx, Store::Postgres);
                }
            }

            #[gpui_kit::test]
            fn $mariadb(cx: &mut TestAppContext) {
                if live() {
                    $check(cx, Store::MariaDb);
                }
            }
        )*
    };
}

on_both_stores! {
    peek_starts_at_the_referenced_row, mariadb_peek_starts_at_the_referenced_row
        => peeks;
    a_searched_row_is_picked_and_applied, mariadb_a_searched_row_is_picked_and_applied
        => picks;
    a_typed_key_is_never_swapped, mariadb_a_typed_key_is_never_swapped
        => types_keys;
    words_are_searched_but_not_written, mariadb_words_are_searched_but_not_written
        => types_words;
    a_composite_key_is_one_step, mariadb_a_composite_key_is_one_step
        => picks_composite;
    an_older_answer_is_dropped, mariadb_an_older_answer_is_dropped
        => drops_older_answer;
    a_read_only_table_peeks, mariadb_a_read_only_table_peeks
        => peeks_read_only;
    a_new_row_picks_a_key, mariadb_a_new_row_picks_a_key
        => picks_in_new_rows;
    a_key_of_text_prefers_the_exact_row, mariadb_a_key_of_text_prefers_the_exact_row
        => picks_text_keys;
    a_failed_read_shows_the_servers_error, mariadb_a_failed_read_shows_the_servers_error
        => shows_errors;
}

/// Table columns of `orders`; column 0 is the row number.
const CUSTOMER: usize = 2;
const NOTE: usize = 3;

/// Customers 2001 to 2130. The names of 2005 and 2010 hold numbers: 2073 is
/// another customer's key, and no customer has 2999.
fn customers(store: Store) -> Scratch {
    let names = |id: u32| match id {
        2005 => "Unit 2073".to_owned(),
        2010 => "Bus 2999".to_owned(),
        2071 => "Dewi Anggraini".to_owned(),
        2073 => "Ratna Sari".to_owned(),
        2090 => "Ratih Permana".to_owned(),
        2120 => "Brata Wijaya".to_owned(),
        id => format!("Person {}", id - 2000),
    };
    let rows: Vec<String> = (2001..=2130)
        .map(|id| format!("({id}, '{}', 'p{}@mail.test', 7)", names(id), id - 2000))
        .collect();
    Scratch::create_in(
        store,
        "f11_customers",
        "id bigint PRIMARY KEY, name varchar(40) NOT NULL, email varchar(60), score integer",
        &format!("INSERT INTO {{table}} VALUES {}", rows.join(", ")),
    )
}

/// Order 1 points at customer 2071, order 2 at none, order 3 at 2100.
fn orders(store: Store, customers: &Scratch, customer_id: &str) -> Scratch {
    Scratch::create_in(
        store,
        "f11_orders",
        &format!(
            "id integer PRIMARY KEY, customer_id bigint {customer_id}, note varchar(40), \
             FOREIGN KEY (customer_id) REFERENCES {}.{} (id)",
            store.schema(),
            customers.name
        ),
        "",
    )
}

const ORDERS: &str =
    "INSERT INTO {table} VALUES (1, 2071, 'first'), (2, NULL, 'second'), (3, 2100, 'third')";

fn open(cx: &mut TestAppContext, dir: &Path, store: Store, table: &Scratch) -> AnyWindowHandle {
    let window = common::open_table_in(cx, dir, store, &table.name, false);
    // A control hears that it lost the keyboard only in an active window.
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    window
}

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

fn see<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    look: impl FnOnce(&mut Window) -> R,
) -> R {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        look(window)
    })
    .unwrap()
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    step(cx, window, |window, cx| window.press(key, cx));
}

/// Types over what the focused input holds.
fn type_over(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(text, cx);
    });
}

/// Lets the pause after typing pass, then waits for the rows.
#[track_caller]
fn searched(cx: &mut TestAppContext, window: AnyWindowHandle, status: &str) {
    cx.executor().advance_clock(Duration::from_millis(400));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "reference-status") == status
    });
}

fn reference_row(window: &Window, index: usize) -> Option<String> {
    window
        .try_find(("reference-row", index))
        .and_then(|row| row.label().map(str::to_owned))
}

fn highlighted(window: &Window) -> Option<String> {
    (0..10usize).find_map(|index| {
        window
            .try_find(("reference-row", index))
            .filter(|row| row.selected() == Some(true))
            .and_then(|row| row.label().map(str::to_owned))
    })
}

#[track_caller]
fn open_rows(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, LIVE_WAIT, |window, _| {
        reference_row(window, 0).is_some()
    });
}

/// Opens the picker on a cell and waits for its first rows.
fn edit(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) {
    step(cx, window, |window, cx| {
        window.double_click(cell_id(row, col), cx)
    });
    assert!(see(cx, window, |window| window
        .try_find("cell-editor")
        .is_some()));
    open_rows(cx, window);
}

fn closed(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    see(cx, window, |window| {
        window.try_find("reference").is_none() && window.try_find("cell-editor").is_none()
    })
}

fn pending(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    see(cx, window, |window| label(window, "pending-count"))
}

fn shown(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    see(cx, window, |window| cell(window, row, col)).unwrap_or_default()
}

fn review_and_apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
}

fn text(value: &str) -> Option<String> {
    Some(value.to_owned())
}

fn has_magnifier(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> bool {
    see(cx, window, |window| {
        window.within(cell_id(row, col)).try_find("peek").is_some()
    })
}

fn peeks(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NULL");
    orders.run(ORDERS);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);

    // The magnifier shows in the cell under the mouse and in the selected
    // one, and never on NULL or on a column without a foreign key.
    assert!(!has_magnifier(cx, window, 0, CUSTOMER));
    step(cx, window, |window, cx| {
        window.hover(cell_id(0, CUSTOMER), cx)
    });
    assert!(has_magnifier(cx, window, 0, CUSTOMER));
    step(cx, window, |window, cx| {
        window.click(cell_id(1, CUSTOMER), cx)
    });
    assert!(!has_magnifier(cx, window, 0, CUSTOMER));
    assert!(!has_magnifier(cx, window, 1, CUSTOMER));
    press(cx, window, "alt-enter");
    assert!(closed(cx, window), "NULL points at no row");
    step(cx, window, |window, cx| window.click(cell_id(0, NOTE), cx));
    assert!(!has_magnifier(cx, window, 0, NOTE));
    step(cx, window, |window, cx| {
        window.click(cell_id(2, CUSTOMER), cx)
    });
    assert!(has_magnifier(cx, window, 2, CUSTOMER));

    step(cx, window, |window, cx| {
        window.hover(cell_id(0, CUSTOMER), cx)
    });
    let magnifier = |window: &mut Window, cx: &mut App| {
        window.within(cell_id(0, CUSTOMER)).click("peek", cx);
    };
    step(cx, window, magnifier);
    open_rows(cx, window);
    see(cx, window, |window| {
        assert_eq!(
            label(window, "reference"),
            format!("{}.{}", store.schema(), customers.name)
        );
        assert_eq!(label(window, "reference-status"), "id = 2071");
        let first = window.find(("reference-row", 0usize));
        assert_eq!(
            first.label(),
            Some("2071 · Dewi Anggraini · p71@mail.test · 7")
        );
        assert_eq!(first.description(), Some("Current value"));
        for (index, start) in [(1, "2072 · "), (2, "2073 · Ratna Sari"), (3, "2074 · ")] {
            let row = reference_row(window, index).unwrap();
            assert!(row.starts_with(start), "{row}");
        }
        // The popover opens right under its cell.
        let cell = window.find(cell_id(0, CUSTOMER)).bounds();
        let popover = window.find("reference").bounds();
        assert!((popover.left() - cell.left()).abs() < px(1.));
        assert!(popover.top() > cell.bottom() && popover.top() < cell.bottom() + px(8.));
    });

    // 60 rows are left from 2071 on: more than one read.
    for _ in 0..12 {
        step(cx, window, |window, cx| {
            window.scroll(
                "reference-table",
                gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-200.))),
                cx,
            )
        });
    }
    settle(cx, window, LIVE_WAIT, |window, cx| {
        window.scroll(
            "reference-table",
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-2_000.))),
            cx,
        );
        window.render_frame(cx);
        reference_row(window, 59).is_some_and(|row| row.starts_with("2130 · "))
    });
    see(cx, window, |window| {
        assert!(window.try_find(("reference-row", 60usize)).is_none());
        assert!(reference_row(window, 55).unwrap().starts_with("2126 · "));
    });

    // The search box has the keyboard.
    step(cx, window, |window, cx| window.input("RAT", cx));
    searched(cx, window, "3 matches in id, name, email");
    see(cx, window, |window| {
        let rows: Vec<String> = (0..4).filter_map(|i| reference_row(window, i)).collect();
        assert_eq!(rows.len(), 3, "a peek lists only the matches: {rows:?}");
        assert!(rows[0].starts_with("2073 · Ratna"));
        assert!(rows[1].starts_with("2090 · Ratih"));
        assert!(rows[2].starts_with("2120 · Brata"));
        assert_eq!(highlighted(window), None, "a peek picks nothing");
        assert!(window.try_find("reference-set-null").is_none());
    });
    type_over(cx, window, "mail");
    searched(cx, window, "50+ matches in id, name, email");
    // Scrolling the old rows to their end does not take the place of the
    // search that is about to start.
    type_over(cx, window, "brata");
    step(cx, window, |window, cx| {
        window.scroll(
            "reference-table",
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-2_000.))),
            cx,
        )
    });
    searched(cx, window, "1 match in id, name, email");

    // Escape gives the keyboard back to the grid, on the peeked cell.
    press(cx, window, "escape");
    assert!(closed(cx, window));
    press(cx, window, "alt-enter");
    open_rows(cx, window);
    assert_eq!(
        see(cx, window, |window| label(window, "reference-status")),
        "id = 2071"
    );
    // A second press on the magnifier closes, and so does a press outside.
    step(cx, window, magnifier);
    assert!(closed(cx, window));
    step(cx, window, magnifier);
    assert!(!closed(cx, window));
    step(cx, window, |window, cx| window.click(cell_id(0, NOTE), cx));
    assert!(closed(cx, window));
    assert_eq!(pending(cx, window), "", "a peek changes nothing");

    // Open table shows the referenced table in its own tab.
    step(cx, window, |window, cx| {
        window.click(cell_id(2, CUSTOMER), cx)
    });
    press(cx, window, "alt-enter");
    open_rows(cx, window);
    step(cx, window, |window, cx| {
        window.click("reference-open-table", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count").contains("130 rows")
            && cell(window, 0, 2).as_deref() == Some("Person 1")
    });
}

fn picks(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NULL");
    orders.run(ORDERS);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);

    edit(cx, window, 0, CUSTOMER);
    see(cx, window, |window| {
        assert_eq!(highlighted(window), None, "nothing is typed yet");
        assert!(window.try_find("cell-set-null").is_none());
        assert!(window.try_find("reference-set-null").is_some());
    });
    step(cx, window, |window, cx| window.input("rat", cx));
    searched(cx, window, "3 matches in id, name, email");
    see(cx, window, |window| {
        assert!(highlighted(window).unwrap().starts_with("2073 · Ratna"));
        // The current row follows the matches.
        let last = window.find(("reference-row", 3usize));
        assert!(last.label().unwrap().starts_with("2071 · Dewi"));
        assert_eq!(last.description(), Some("Current value"));
    });
    press(cx, window, "down");
    press(cx, window, "down");
    press(cx, window, "up");
    assert!(
        see(cx, window, |window| highlighted(window))
            .unwrap()
            .starts_with("2090 · ")
    );
    press(cx, window, "enter");
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2090");
    assert_eq!(pending(cx, window), "1 change");

    // Escape leaves the cell alone, typed text and highlight included.
    edit(cx, window, 2, CUSTOMER);
    step(cx, window, |window, cx| window.input("brata", cx));
    searched(cx, window, "1 match in id, name, email");
    press(cx, window, "escape");
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 2, CUSTOMER), "2100");
    assert_eq!(pending(cx, window), "1 change");

    // A click picks a row, here in a cell that is NULL.
    edit(cx, window, 1, CUSTOMER);
    assert!(see(cx, window, |window| {
        reference_row(window, 0).unwrap().starts_with("2001 · ")
    }));
    step(cx, window, |window, cx| window.input("brata", cx));
    searched(cx, window, "1 match in id, name, email");
    step(cx, window, |window, cx| {
        window.click(("reference-row", 0usize), cx)
    });
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 1, CUSTOMER), "2120");

    edit(cx, window, 2, CUSTOMER);
    step(cx, window, |window, cx| {
        window.click("reference-set-null", cx)
    });
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 2, CUSTOMER), "NULL");
    assert_eq!(pending(cx, window), "3 changes");

    review_and_apply(cx, window);
    assert_eq!(
        orders.rows("id, customer_id, note", "id"),
        [
            [text("1"), text("2090"), text("first")],
            [text("2"), text("2120"), text("second")],
            [text("3"), None, text("third")],
        ]
    );
}

fn types_keys(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NOT NULL");
    orders.run("INSERT INTO {table} VALUES (1, 2071, 'first'), (2, 2072, 'second')");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);
    let undo = |cx: &mut TestAppContext| {
        press(cx, window, "ctrl-z");
        assert_eq!(pending(cx, window), "");
    };

    // Enter before the search has answered.
    edit(cx, window, 0, CUSTOMER);
    assert!(
        see(cx, window, |window| window
            .try_find("reference-set-null")
            .is_none()),
        "the column is NOT NULL"
    );
    step(cx, window, |window, cx| {
        window.input("2073", cx);
        window.press("enter", cx);
    });
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2073");
    undo(cx);

    // Enter after it: the row with the key comes before the lower row that
    // has the number in its name.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("2073", cx));
    searched(cx, window, "2 matches in id, name, email");
    see(cx, window, |window| {
        assert!(highlighted(window).unwrap().starts_with("2073 · Ratna"));
        assert!(
            reference_row(window, 1)
                .unwrap()
                .starts_with("2005 · Unit 2073")
        );
    });
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2073");
    undo(cx);

    // No row has the key 2999, and one has it in its name.
    for key in ["enter", "tab"] {
        edit(cx, window, 0, CUSTOMER);
        step(cx, window, |window, cx| window.input("2999", cx));
        searched(cx, window, "1 match in id, name, email");
        assert_eq!(see(cx, window, |window| highlighted(window)), None);
        press(cx, window, key);
        if key == "tab" {
            press(cx, window, "escape");
        }
        assert!(closed(cx, window));
        assert_eq!(shown(cx, window, 0, CUSTOMER), "2999", "{key}");
        undo(cx);
    }
    // The peek says that no row has the typed key, and the picker shows the
    // row of a key typed before any other row was read.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("2999", cx));
    press(cx, window, "enter");
    press(cx, window, "alt-enter");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "reference-empty") == "No row has id = 2999"
    });
    type_over(cx, window, "2130");
    searched(cx, window, "1 match in id, name, email");
    assert_eq!(
        see(cx, window, |window| reference_row(window, 0)).as_deref(),
        Some("2130 · Person 130 · p130@mail.test · 7")
    );
    press(cx, window, "escape");
    undo(cx);
    // Down still reaches the match.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("2999", cx));
    searched(cx, window, "1 match in id, name, email");
    press(cx, window, "down");
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2010");
}

fn types_words(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NULL");
    orders.run(ORDERS);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);

    // Words are no value for a number column. Enter waits for their rows.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| {
        window.input("ratih", cx);
        window.press("enter", cx);
    });
    assert!(!closed(cx, window));
    assert_eq!(pending(cx, window), "");
    searched(cx, window, "1 match in id, name, email");
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2090");
    press(cx, window, "ctrl-z");

    // Without a match Enter writes nothing, and leaving the cell neither.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("nobody", cx));
    searched(cx, window, "No matches in id, name, email");
    press(cx, window, "enter");
    assert!(!closed(cx, window));
    step(cx, window, |window, cx| window.click(cell_id(0, NOTE), cx));
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2071");
    assert_eq!(pending(cx, window), "");

    // A click elsewhere keeps a typed key, as in every other cell.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("2080", cx));
    step(cx, window, |window, cx| window.click(cell_id(0, NOTE), cx));
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2080");
}

/// Regions keyed by tenant and code, the code not unique on its own.
fn picks_composite(cx: &mut TestAppContext, store: Store) {
    let schema = store.schema();
    let regions = Scratch::create_in(
        store,
        "f11_regions",
        "tenant integer NOT NULL, code integer NOT NULL, name varchar(20), \
         PRIMARY KEY (tenant, code)",
        "INSERT INTO {table} VALUES (1, 5, 'North'), (1, 6, 'East'), (2, 5, 'South'), \
         (2, 7, 'West')",
    );
    let sites = Scratch::create_in(
        store,
        "f11_sites",
        &format!(
            "id integer PRIMARY KEY, tenant_id integer, region integer, note varchar(20), \
             CONSTRAINT a_{name} FOREIGN KEY (tenant_id, region) \
             REFERENCES {schema}.{name} (tenant, code), \
             CONSTRAINT b_{name} FOREIGN KEY (tenant_id, region) \
             REFERENCES {schema}.{name} (tenant, code)",
            name = regions.name
        ),
        "INSERT INTO {table} VALUES (1, 1, 6, 'a'), (2, 1, NULL, 'b')",
    );
    let (tenant, region) = (2, 3);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &sites);

    // Half a key points at no row.
    step(cx, window, |window, cx| {
        window.click(cell_id(1, tenant), cx)
    });
    assert!(!has_magnifier(cx, window, 1, tenant));

    step(cx, window, |window, cx| {
        window.click(cell_id(0, region), cx)
    });
    press(cx, window, "alt-enter");
    open_rows(cx, window);
    see(cx, window, |window| {
        assert_eq!(label(window, "reference-status"), "tenant = 1, code = 6");
        let rows: Vec<String> = (0..5).filter_map(|i| reference_row(window, i)).collect();
        assert_eq!(rows, ["1 · 6 · East", "2 · 5 · South", "2 · 7 · West"]);
    });
    press(cx, window, "escape");

    // One pick fills both cells, and one undo takes both back.
    edit(cx, window, 0, region);
    step(cx, window, |window, cx| window.input("west", cx));
    searched(cx, window, "1 match in tenant, code, name");
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, tenant), "2");
    assert_eq!(shown(cx, window, 0, region), "7");
    assert_eq!(pending(cx, window), "1 change");
    press(cx, window, "ctrl-z");
    assert_eq!(shown(cx, window, 0, tenant), "1");
    assert_eq!(shown(cx, window, 0, region), "6");
    assert_eq!(pending(cx, window), "");
    press(cx, window, "ctrl-y");

    // A typed code stays with the row's own tenant: tenant 1 has a 5 too.
    edit(cx, window, 0, region);
    step(cx, window, |window, cx| window.input("5", cx));
    searched(cx, window, "2 matches in tenant, code, name");
    assert_eq!(
        see(cx, window, |window| highlighted(window)).as_deref(),
        Some("2 · 5 · South")
    );
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, tenant), "2");
    assert_eq!(shown(cx, window, 0, region), "5");

    // Set NULL clears the whole key.
    edit(cx, window, 1, region);
    step(cx, window, |window, cx| {
        window.click("reference-set-null", cx)
    });
    review_and_apply(cx, window);
    assert_eq!(
        sites.rows("id, tenant_id, region", "id"),
        [[text("1"), text("2"), text("5")], [text("2"), None, None],]
    );
}

/// Set NULL would clear every column of the key, and one is `NOT NULL`. The
/// column that allows it still takes `NULL` alone from its cell's menu keys.
#[gpui_kit::test]
fn a_key_with_a_not_null_column_offers_no_set_null(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let regions = Scratch::create(
        "f11_regions",
        "tenant integer NOT NULL, code integer NOT NULL, PRIMARY KEY (tenant, code)",
        "INSERT INTO {table} VALUES (1, 5)",
    );
    let sites = Scratch::create(
        "f11_sites",
        &format!(
            "id integer PRIMARY KEY, region integer, tenant_id integer NOT NULL, \
             FOREIGN KEY (tenant_id, region) REFERENCES public.{} (tenant, code)",
            regions.name
        ),
        "INSERT INTO {table} VALUES (1, 5, 1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &sites);
    edit(cx, window, 0, 2);
    assert!(see(cx, window, |window| {
        window.try_find("reference-set-null").is_none()
    }));
    press(cx, window, "ctrl-shift-backspace");
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 0, 2), "NULL");
    assert_eq!(shown(cx, window, 0, 3), "1");
}

/// Holds the search for `rat` on the server, types on, and lets it answer.
fn drops_older_answer(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NULL");
    orders.run(ORDERS);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);

    edit(cx, window, 0, CUSTOMER);
    let (lock, unlock) = match store {
        Store::Postgres => (
            "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE",
            "COMMIT",
        ),
        Store::MariaDb => ("LOCK TABLES {table} WRITE", "UNLOCK TABLES"),
    };
    customers.run(lock);
    step(cx, window, |window, cx| window.input("rat", cx));
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    // Typed on, and still within the pause before the next search.
    step(cx, window, |window, cx| window.input("ih", cx));
    customers.run(unlock);
    // The connection runs one call at a time, so a call that has answered
    // here came after the held search.
    std::thread::sleep(Duration::from_millis(500));
    cx.run_until_parked();
    see(cx, window, |window| {
        assert_eq!(label(window, "reference-status"), "Searching…");
        assert_eq!(highlighted(window), None);
        assert!(reference_row(window, 0).unwrap().starts_with("2071 · "));
    });
    searched(cx, window, "1 match in id, name, email");
    assert!(
        see(cx, window, |window| highlighted(window))
            .unwrap()
            .starts_with("2090 · Ratih")
    );
}

fn peeks_read_only(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let log = Scratch::create_in(
        store,
        "f11_log",
        &format!(
            "line integer, customer_id bigint, \
             FOREIGN KEY (customer_id) REFERENCES {}.{} (id)",
            store.schema(),
            customers.name
        ),
        "INSERT INTO {table} VALUES (1, 2071)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &log);
    assert!(see(cx, window, |window| window
        .try_find("read-only")
        .is_some()));

    for open in ["magnifier", "double-click", "f2"] {
        step(cx, window, |window, cx| match open {
            "magnifier" => {
                window.hover(cell_id(0, CUSTOMER), cx);
                window.render_frame(cx);
                window.within(cell_id(0, CUSTOMER)).click("peek", cx);
            }
            "double-click" => window.double_click(cell_id(0, CUSTOMER), cx),
            _ => window.press("f2", cx),
        });
        open_rows(cx, window);
        see(cx, window, |window| {
            assert!(window.try_find("cell-editor").is_none(), "{open}");
            assert!(window.try_find("reference-search").is_some(), "{open}");
            assert!(window.try_find("reference-set-null").is_none(), "{open}");
        });
        // A click on a row picks nothing, and leaves the keyboard in the
        // search box.
        step(cx, window, |window, cx| {
            window.click(("reference-row", 1usize), cx)
        });
        assert_eq!(shown(cx, window, 0, CUSTOMER), "2071");
        see(cx, window, |window| {
            assert_eq!(window.find("reference-search").focused(), Some(true));
        });
        press(cx, window, "escape");
        assert!(closed(cx, window), "{open}");
    }
}

fn picks_in_new_rows(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NOT NULL");
    orders.run("INSERT INTO {table} VALUES (1, 2071, 'first')");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);

    step(cx, window, |window, cx| window.click("add-row", cx));
    step(cx, window, |window, cx| window.input("7", cx));
    // Tab goes on to the foreign key and opens its picker.
    press(cx, window, "tab");
    open_rows(cx, window);
    step(cx, window, |window, cx| window.input("brata", cx));
    searched(cx, window, "1 match in id, name, email");
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, CUSTOMER), "2120");

    // The peek of a new row shows the row its insert would point at.
    press(cx, window, "alt-enter");
    settle(cx, window, LIVE_WAIT, |window, _| {
        reference_row(window, 0).is_some_and(|row| row.starts_with("2120 · Brata"))
    });
    press(cx, window, "escape");

    // A duplicate brings the key along, and its id waits for the user.
    step(cx, window, |window, cx| {
        window.click(cell_id(0, CUSTOMER), cx)
    });
    press(cx, window, "ctrl-shift-d");
    type_over(cx, window, "8");
    press(cx, window, "tab");
    open_rows(cx, window);
    assert!(see(cx, window, |window| {
        window.find(("reference-row", 0usize)).description() == Some("Current value")
    }));
    step(cx, window, |window, cx| window.input("ratna", cx));
    searched(cx, window, "1 match in id, name, email");
    press(cx, window, "enter");

    review_and_apply(cx, window);
    assert_eq!(
        orders.rows("id, customer_id", "id"),
        [
            [text("1"), text("2071")],
            [text("7"), text("2120")],
            [text("8"), text("2073")],
        ]
    );
}

fn picks_text_keys(cx: &mut TestAppContext, store: Store) {
    let countries = Scratch::create_in(
        store,
        "f11_countries",
        "code varchar(4) PRIMARY KEY, name varchar(40) NOT NULL",
        "INSERT INTO {table} VALUES ('AU', 'Australia'), ('ID', 'Indonesia'), \
         ('RU', 'Russia'), ('US', 'United States')",
    );
    let people = Scratch::create_in(
        store,
        "f11_people",
        &format!(
            "id integer PRIMARY KEY, country varchar(4), note varchar(9), \
             FOREIGN KEY (country) REFERENCES {}.{} (code)",
            store.schema(),
            countries.name
        ),
        "INSERT INTO {table} VALUES (1, 'ID', 'a')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &people);

    // `US` is in the names of three countries before it.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("US", cx));
    searched(cx, window, "3 matches in code, name");
    assert_eq!(
        see(cx, window, |window| highlighted(window)).as_deref(),
        Some("US · United States")
    );
    press(cx, window, "enter");
    assert_eq!(shown(cx, window, 0, CUSTOMER), "US");
    press(cx, window, "ctrl-z");

    // Without an exact row the first match is highlighted.
    edit(cx, window, 0, CUSTOMER);
    step(cx, window, |window, cx| window.input("united", cx));
    searched(cx, window, "1 match in code, name");
    assert!(see(cx, window, |window| highlighted(window)).is_some());
    // Leaving the cell writes no search words.
    step(cx, window, |window, cx| window.click(cell_id(0, NOTE), cx));
    assert!(closed(cx, window));
    assert_eq!(shown(cx, window, 0, CUSTOMER), "ID");
    assert_eq!(pending(cx, window), "");
}

fn shows_errors(cx: &mut TestAppContext, store: Store) {
    let customers = customers(store);
    let orders = orders(store, &customers, "NULL");
    orders.run(ORDERS);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &orders);
    step(cx, window, |window, cx| {
        window.click(cell_id(0, CUSTOMER), cx)
    });
    // The tab still knows the column by its old name.
    customers.run("ALTER TABLE {table} RENAME COLUMN id TO customer_no");
    press(cx, window, "alt-enter");
    settle(cx, window, LIVE_WAIT, |window, _| {
        let error = label(window, "reference-error");
        error.contains("id") && error.contains('(')
    });
    press(cx, window, "escape");
    assert!(closed(cx, window));
}

/// The columns of the popover: the menu has a search box that takes the
/// keyboard, the key always shows, and the tab keeps the choice.
#[gpui_kit::test]
fn the_column_menu_picks_the_columns(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let columns: Vec<String> = (1..=30).map(|n| format!("field_{n} varchar(20)")).collect();
    let wide = Scratch::create(
        "f11_wide",
        &format!("{}, id integer PRIMARY KEY", columns.join(", ")),
        "INSERT INTO {table} (id, field_27) VALUES (1, 'far right'), (2, 'other')",
    );
    let child = Scratch::create(
        "f11_wide_child",
        &format!(
            "id integer PRIMARY KEY, wide_id integer REFERENCES public.{} (id)",
            wide.name
        ),
        "INSERT INTO {table} VALUES (1, 1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &child);

    // In the picker, whose keyboard is in the cell.
    edit(cx, window, 0, CUSTOMER);
    let before = see(cx, window, |window| reference_row(window, 0)).unwrap();
    assert!(before.starts_with("1 · NULL"), "the key comes first");
    assert!(!before.contains("far right"));
    step(cx, window, |window, cx| {
        window.click("reference-columns-open", cx)
    });
    step(cx, window, |window, cx| window.input("_27", cx));
    see(cx, window, |window| {
        assert!(window.try_find("cell-editor").is_some());
        assert!(window.try_find("reference-column:field_27").is_some());
        assert!(window.try_find("reference-column:field_2").is_none());
    });
    step(cx, window, |window, cx| {
        window.click("reference-column:field_27", cx)
    });
    let after = see(cx, window, |window| reference_row(window, 0)).unwrap();
    assert!(after.ends_with("far right"), "{after}");

    // Escape closes the menu, then the editor.
    press(cx, window, "escape");
    see(cx, window, |window| {
        assert!(window.try_find("reference-columns-search").is_none());
        assert!(window.try_find("cell-editor").is_some());
    });
    press(cx, window, "escape");
    assert!(closed(cx, window));
    assert_eq!(pending(cx, window), "");

    press(cx, window, "alt-enter");
    open_rows(cx, window);
    assert_eq!(
        see(cx, window, |window| reference_row(window, 0)).unwrap(),
        after
    );
    // The peek closes its menu first too, and goes on with its own search.
    step(cx, window, |window, cx| {
        window.click("reference-columns-open", cx)
    });
    step(cx, window, |window, cx| window.input("_27", cx));
    press(cx, window, "escape");
    see(cx, window, |window| {
        assert!(window.try_find("reference-columns-search").is_none());
        assert_eq!(window.find("reference-search").focused(), Some(true));
    });
    press(cx, window, "escape");
    assert!(closed(cx, window));
}

/// The referenced table is in another schema, or on MariaDB in another
/// database, and the referenced row is on the last line of a short window.
#[gpui_kit::test]
fn a_key_into_another_schema_peeks_there(cx: &mut TestAppContext) {
    if live() {
        peeks_elsewhere(cx, Store::Postgres);
    }
}

#[gpui_kit::test]
fn mariadb_a_key_into_another_database_peeks_there(cx: &mut TestAppContext) {
    if live() {
        peeks_elsewhere(cx, Store::MariaDb);
    }
}

/// A schema, or on MariaDB a database, with a table `places`. It is dropped
/// with the value; the table that points at it goes first.
struct Elsewhere {
    name: String,
    admin: Arc<dyn SqlDriver>,
}

impl Elsewhere {
    fn create(store: Store) -> Self {
        let admin: Arc<dyn SqlDriver> = match store {
            Store::Postgres => store.driver(),
            // The app's user may not create a database there.
            Store::MariaDb => {
                let config = SqlConfig {
                    port: 13306,
                    user: "root".into(),
                    ..common::dev_postgres()
                };
                block(async move {
                    MariaDbDriver::connect(&config, Some(&Secret::new("krust-dev-root"))).await
                })
                .map(Arc::new)
                .expect("connect to the dev MariaDB as root")
            }
        };
        let elsewhere = Self {
            name: format!("f11_elsewhere_{}", std::process::id()),
            admin,
        };
        elsewhere.run("CREATE SCHEMA {name}");
        elsewhere.run("CREATE TABLE {name}.places (id integer PRIMARY KEY, name varchar(9))");
        elsewhere.run("INSERT INTO {name}.places VALUES (1, 'here'), (2, 'there')");
        elsewhere
    }

    fn run(&self, sql: &str) {
        let sql = sql.replace("{name}", &self.name);
        let admin = self.admin.clone();
        block(async move { admin.execute(&sql).await }).expect("the statement runs");
    }
}

impl Drop for Elsewhere {
    fn drop(&mut self) {
        let sql = format!(
            "DROP TABLE IF EXISTS {name}.places; DROP SCHEMA IF EXISTS {name}",
            name = self.name
        );
        let admin = self.admin.clone();
        if let Err(error) = block(async move { admin.execute(&sql).await }) {
            eprintln!("could not drop {}: {error}", self.name);
        }
    }
}

fn peeks_elsewhere(cx: &mut TestAppContext, store: Store) {
    // Dropped after the table that points into it.
    let elsewhere = Elsewhere::create(store);
    if store == Store::MariaDb {
        elsewhere.run("GRANT SELECT, REFERENCES ON {name}.* TO krust");
    }
    let rows: Vec<String> = (1..=40).map(|id| format!("({id}, 1)")).collect();
    let child = Scratch::create_in(
        store,
        "f11_child",
        &format!(
            "id integer PRIMARY KEY, place integer, \
             FOREIGN KEY (place) REFERENCES {}.places (id)",
            elsewhere.name
        ),
        &format!("INSERT INTO {{table}} VALUES {}", rows.join(", ")),
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &child);
    let last = see(cx, window, |window| {
        (0..40)
            .filter(|&row| {
                window
                    .try_find(cell_id(row, CUSTOMER))
                    .is_some_and(|cell| cell.visible())
            })
            .max()
            .unwrap()
    }) - 1;
    step(cx, window, |window, cx| {
        window.click(cell_id(last, CUSTOMER), cx)
    });
    press(cx, window, "alt-enter");
    open_rows(cx, window);
    see(cx, window, |window| {
        assert_eq!(
            label(window, "reference"),
            format!("{}.places", elsewhere.name)
        );
        assert_eq!(reference_row(window, 0).as_deref(), Some("1 · here"));
        // No room below the cell, so the popover sits above it.
        let cell = window.find(cell_id(last, CUSTOMER)).bounds();
        assert!(window.find("reference").bounds().bottom() < cell.top());
    });
    // Scrolled out of view, a cell takes its popover with it.
    step(cx, window, |window, cx| window.click(cell_id(0, 1), cx));
    step(cx, window, |window, cx| {
        window.click(cell_id(0, CUSTOMER), cx)
    });
    press(cx, window, "alt-enter");
    open_rows(cx, window);
    step(cx, window, |window, cx| {
        window.scroll(
            cell_id(last, CUSTOMER),
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-2_000.))),
            cx,
        )
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("reference").is_none()
    });
    step(cx, window, |window, cx| {
        window.scroll(
            cell_id(30, CUSTOMER),
            gpui_kit::ScrollDelta::Pixels(point(px(0.), px(2_000.))),
            cx,
        )
    });
    assert!(closed(cx, window), "it does not come back");
    if store == Store::MariaDb {
        elsewhere.run("REVOKE ALL PRIVILEGES ON {name}.* FROM krust");
        step(cx, window, |window, cx| window.click(cell_id(1, 1), cx));
        step(cx, window, |window, cx| {
            window.click(cell_id(1, CUSTOMER), cx)
        });
        press(cx, window, "alt-enter");
        settle(cx, window, LIVE_WAIT, |window, _| {
            label(window, "reference-error").contains("command denied")
        });
    }
}
