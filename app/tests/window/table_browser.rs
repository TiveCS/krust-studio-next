//! The table browser against the dev Postgres and MariaDB in
//! `dev/compose.yaml`, driven through the real window with pointer and
//! keyboard input. Every test here is live: it runs when `KRUST_LIVE=1`.
//! Each check runs on Postgres, and the `mariadb_` tests run it on MariaDB.

use crate::common;

use std::{path::Path, time::Duration};

use crate::common::{LIVE_WAIT, Store, cell, cell_id, label};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ScrollDelta, TestAppContext, point, px,
    test::TestWindowExt as _,
};

fn open(cx: &mut TestAppContext, dir: &Path, store: Store, table: &str) -> AnyWindowHandle {
    common::open_table_in(cx, dir, store, table, false)
}

/// Table column of each `type_matrix` column; column 0 is the row number.
/// The values are the server's text with `TimeZone` UTC, as the `P1`
/// conformance suite expects them, for rows 1, 2 and 3.
#[rustfmt::skip]
const POSTGRES_TYPE_MATRIX: [(&str, [Option<&str>; 3]); 24] = [
    ("id", [Some("1"), Some("2"), Some("3")]),
    ("c_bool", [Some("t"), Some("f"), None]),
    ("c_smallint", [Some("12"), Some("-32768"), None]),
    ("c_integer", [Some("42"), Some("2147483647"), None]),
    ("c_bigint", [Some("1234567890123"), Some("9223372036854775807"), None]),
    ("c_numeric", [Some("12345.6789000000"), Some("9999999999999999999999999999.9999999999"), None]),
    ("c_real", [Some("3.25"), Some("-1.5e-30"), None]),
    ("c_double", [Some("2.718281828459045"), Some("1.7976931348623157e+308"), None]),
    ("c_text", [Some("plain text"), Some("NULL"), None]),
    ("c_varchar", [Some("varchar value"), Some(""), None]),
    ("c_char", [Some("char    "), Some("x       "), None]),
    ("c_date", [Some("2026-12-12"), Some("0001-01-01"), None]),
    ("c_time", [Some("08:30:00"), Some("23:59:59.999999"), None]),
    ("c_timetz", [Some("08:30:00+07"), Some("23:59:59.999999-12"), None]),
    ("c_timestamp", [Some("2026-12-12 08:30:00"), Some("1999-12-31 23:59:59.999999"), None]),
    ("c_timestamptz", [Some("2026-12-12 01:30:00+00"), Some("1970-01-01 00:00:00+00"), None]),
    ("c_interval", [Some("1 day 02:03:04"), Some("-2 years -10 mons"), None]),
    ("c_uuid", [Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"), Some("00000000-0000-0000-0000-000000000000"), None]),
    ("c_json", [Some(r#"{"name": "krust", "tags": ["a", "b"]}"#), Some(r#"{"emoji": "🦀", "quote": "a \"b\" c", "nested": {"n": null}}"#), None]),
    ("c_jsonb", [Some(r#"{"name": "krust", "tags": ["a", "b"]}"#), Some(r#"{"emoji": "🦀", "quote": "a \"b\" c", "nested": {"n": null}}"#), None]),
    ("c_bytea", [Some(r"\xdeadbeef · 4 bytes"), Some(r"\x00ff00 · 3 bytes"), None]),
    ("c_inet", [Some("192.168.1.10"), Some("2001:db8::1"), None]),
    ("c_int_array", [Some("{1,2,3}"), Some("{}"), None]),
    ("c_text_array", [Some(r#"{alpha,"beta gamma"}"#), Some(r#"{NULL,"","comma, inside"}"#), None]),
];

/// The MariaDB `type_matrix` as the `P2` conformance suite expects it, with
/// bytes as the grid shows them.
#[rustfmt::skip]
const MARIADB_TYPE_MATRIX: [(&str, [Option<&str>; 3]); 25] = [
    ("id", [Some("1"), Some("2"), Some("3")]),
    ("c_bool", [Some("1"), Some("0"), None]),
    ("c_tinyint", [Some("12"), Some("-128"), None]),
    ("c_smallint", [Some("1234"), Some("-32768"), None]),
    ("c_int", [Some("42"), Some("2147483647"), None]),
    ("c_bigint", [Some("1234567890123"), Some("9223372036854775807"), None]),
    ("c_bigint_u", [Some("1234567890123"), Some("18446744073709551615"), None]),
    ("c_decimal", [Some("12345.6789000000"), Some("9999999999999999999999999999.9999999999"), None]),
    ("c_float", [Some("3.25"), Some("-1.5e-30"), None]),
    ("c_double", [Some("2.718281828459045"), Some("1.7976931348623157e308"), None]),
    ("c_varchar", [Some("varchar value"), Some(""), None]),
    ("c_char", [Some("char"), Some("x"), None]),
    ("c_text", [Some("plain text"), Some("NULL"), None]),
    ("c_date", [Some("2026-12-12"), Some("1000-01-01"), None]),
    ("c_time", [Some("08:30:00.000000"), Some("-838:59:59.000000"), None]),
    ("c_datetime", [Some("2026-12-12 08:30:00.000000"), Some("9999-12-31 23:59:59.999999"), None]),
    ("c_timestamp", [Some("2026-12-12 01:30:00.000000"), Some("2038-01-19 03:14:07.999999"), None]),
    ("c_year", [Some("2026"), Some("1901"), None]),
    ("c_json", [Some(r#"{"name": "krust", "tags": ["a", "b"]}"#), Some(r#"{"emoji": "🦀", "quote": "a \"b\" c", "nested": {"n": null}}"#), None]),
    ("c_blob", [Some(r"\xdeadbeef · 4 bytes"), Some(r"\x00ff00 · 3 bytes"), None]),
    ("c_varbinary", [Some(r"\x0102 · 2 bytes"), Some(r"\x · 0 bytes"), None]),
    ("c_enum", [Some("paid"), Some("new"), None]),
    ("c_set", [Some("red,blue"), Some(""), None]),
    ("c_uuid", [Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"), Some("00000000-0000-0000-0000-000000000000"), None]),
    ("c_inet6", [Some("::ffff:192.168.1.10"), Some("2001:db8::1"), None]),
];

#[gpui_kit::test]
fn type_matrix_shows_every_seed_value_and_null_as_a_token(cx: &mut TestAppContext) {
    type_matrix_values(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_type_matrix_shows_every_seed_value_and_null_as_a_token(cx: &mut TestAppContext) {
    type_matrix_values(cx, Store::MariaDb);
}

fn type_matrix_values(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let expected: &[(&str, [Option<&str>; 3])] = match store {
        Store::Postgres => &POSTGRES_TYPE_MATRIX,
        Store::MariaDb => &MARIADB_TYPE_MATRIX,
    };
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "type_matrix");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });

    // Scroll right across the columns, reading the cells on screen.
    let mut seen = vec![[const { None::<String> }; 3]; expected.len()];
    let mut nulls = vec![[false; 3]; expected.len()];
    for _ in 0..40 {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            for (col, cells) in seen.iter_mut().enumerate() {
                for (row, slot) in cells.iter_mut().enumerate() {
                    if let Some(text) = cell(window, row, col + 1) {
                        nulls[col][row] = window
                            .within(cell_id(row, col + 1))
                            .try_find("null")
                            .is_some();
                        *slot = Some(text);
                    }
                }
            }
            window.scroll("table", ScrollDelta::Pixels(point(px(-300.), px(0.))), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    for (col, (name, values)) in expected.iter().enumerate() {
        for (row, expected) in values.iter().enumerate() {
            let shown = seen[col][row].as_deref();
            match expected {
                Some(text) => {
                    assert_eq!(shown, Some(*text), "{name} row {}", row + 1);
                    assert!(!nulls[col][row], "{name} row {} is not NULL", row + 1);
                }
                None => {
                    assert_eq!(shown, Some("NULL"), "{name} row {}", row + 1);
                    assert!(
                        nulls[col][row],
                        "{name} row {} shows the NULL token",
                        row + 1
                    );
                }
            }
        }
    }
}

#[gpui_kit::test]
fn big_table_scrolls_to_row_900_000_without_loading_every_row(cx: &mut TestAppContext) {
    big_table_scroll(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_big_table_scrolls_to_row_900_000_without_loading_every_row(cx: &mut TestAppContext) {
    big_table_scroll(cx, Store::MariaDb);
}

fn big_table_scroll(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "big_table");
    cx.update_window(window, |_, window, _| {
        let count = label(window, "row-count");
        match store {
            Store::Postgres => assert_eq!(count, "~1,000,000 rows"),
            // InnoDB samples pages for its guess, so it is near, not exact.
            Store::MariaDb => {
                let rows: u64 = count
                    .strip_prefix('~')
                    .and_then(|count| count.strip_suffix(" rows"))
                    .and_then(|rows| rows.replace(',', "").parse().ok())
                    .unwrap_or_else(|| panic!("row count: {count}"));
                assert!((900_000..=1_100_000).contains(&rows), "row count: {count}");
            }
        }
        assert_eq!(cell(window, 0, 1).as_deref(), Some("1"));
    })
    .unwrap();

    // One wheel scroll down by 899,999 rows of 28 px.
    cx.update_window(window, |_, window, cx| {
        window.scroll(
            "table",
            ScrollDelta::Pixels(point(px(0.), px(-28. * 899_999.))),
            cx,
        );
    })
    .unwrap();
    let mut first = 0;
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        let status = label(window, "grid-status");
        let Some(rows) = status.strip_prefix("Rows ") else {
            return false;
        };
        first = rows
            .split('–')
            .next()
            .unwrap()
            .replace(',', "")
            .parse::<usize>()
            .unwrap();
        (first - 1..first + 5).all(|row| cell(window, row, 1).is_some())
    });
    assert!(
        (899_000..=901_000).contains(&first),
        "the grid shows row {first}"
    );
    cx.update_window(window, |_, window, _| {
        // The primary key orders the rows, so row n holds id n.
        for row in first - 1..first + 5 {
            assert_eq!(cell(window, row, 1), Some((row + 1).to_string()));
            assert_eq!(cell(window, row, 0), Some((row + 1).to_string()));
        }
        let status = label(window, "grid-status");
        assert!(status.contains("last page"), "status: {status}");
    })
    .unwrap();

    // Up 1,000 rows: the pages there end right before held pages, so the
    // grid reads them backward from those pages' first rows.
    cx.update_window(window, |_, window, cx| {
        window.scroll(
            "table",
            ScrollDelta::Pixels(point(px(0.), px(28. * 1_000.))),
            cx,
        );
    })
    .unwrap();
    let mut above = 0;
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        let status = label(window, "grid-status");
        let Some(rows) = status.strip_prefix("Rows ") else {
            return false;
        };
        above = rows
            .split('–')
            .next()
            .unwrap()
            .replace(',', "")
            .parse::<usize>()
            .unwrap();
        above < first && (above - 1..above + 5).all(|row| cell(window, row, 1).is_some())
    });
    assert!(
        (first - 1_100..=first - 900).contains(&above),
        "the grid shows row {above} after row {first}"
    );
    cx.update_window(window, |_, window, _| {
        for row in above - 1..above + 5 {
            assert_eq!(cell(window, row, 0), Some((row + 1).to_string()));
        }
    })
    .unwrap();
}

/// Table column of `c_text` in `type_matrix`.
fn c_text(store: Store) -> usize {
    match store {
        Store::Postgres => 9,
        Store::MariaDb => 13,
    }
}

/// The text of a cell, scrolling the grid right until its column is on
/// screen: the grid renders only the columns in view.
fn reveal(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    for _ in 0..40 {
        let shown = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let shown = cell(window, row, col);
                if shown.is_none() {
                    window.scroll("table", ScrollDelta::Pixels(point(px(-200.), px(0.))), cx);
                }
                shown
            })
            .unwrap();
        if let Some(text) = shown {
            return text;
        }
        cx.run_until_parked();
    }
    panic!("cell ({row}, {col}) never came on screen");
}

/// Waits until the toolbar shows `rows`.
fn settle_rows(cx: &mut TestAppContext, window: AnyWindowHandle, rows: &str) {
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == rows && cell(window, 0, 0).is_some()
    });
}

#[gpui_kit::test]
fn sorting_a_column_cycles_ascending_descending_and_off(cx: &mut TestAppContext) {
    sort_cycle(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_sorting_a_column_cycles_ascending_descending_and_off(cx: &mut TestAppContext) {
    sort_cycle(cx, Store::MariaDb);
}

fn sort_cycle(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "type_matrix");
    settle_rows(cx, window, "3 rows");

    // Sort by `c_integer` or `c_int`. Postgres sorts NULL as the largest
    // value: last ascending, first descending. MariaDB sorts it as the
    // smallest. The NULL is in the row with id 3.
    let col = match store {
        Store::Postgres => 4,
        Store::MariaDb => 5,
    };
    let header = ("th", col);
    // The ids of the rows from the top, after each click.
    let (ascending, descending) = match store {
        Store::Postgres => (["1", "2", "3"], ["3", "2", "1"]),
        Store::MariaDb => (["3", "1", "2"], ["2", "1", "3"]),
    };
    let value = |id: &str| match id {
        "1" => "42",
        "2" => "2147483647",
        _ => "NULL",
    };
    let expect = |ids: [&str; 3], cx: &mut TestAppContext| {
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            (0..3).all(|row| {
                cell(window, row, 1).as_deref() == Some(ids[row])
                    && cell(window, row, col).as_deref() == Some(value(ids[row]))
            })
        });
    };
    for ids in [ascending, descending] {
        cx.update_window(window, |_, window, cx| window.click(header, cx))
            .unwrap();
        expect(ids, cx);
    }
    // Off: the primary key orders the rows again.
    cx.update_window(window, |_, window, cx| window.click(header, cx))
        .unwrap();
    expect(["1", "2", "3"], cx);
}

#[gpui_kit::test]
fn a_filter_built_from_menus_narrows_the_rows_and_its_chip_clears_it(cx: &mut TestAppContext) {
    filter_from_menus(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_filter_built_from_menus_narrows_the_rows_and_its_chip_clears_it(
    cx: &mut TestAppContext,
) {
    filter_from_menus(cx, Store::MariaDb);
}

fn filter_from_menus(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "type_matrix");
    settle_rows(cx, window, "3 rows");
    let c_text = c_text(store);

    // Filter > column c_text > value "plain". The editor starts on `id`
    // with `=`, and a text column then starts on "contains" by itself.
    // Typing in the column list's search box and pressing Enter picks the
    // first match.
    cx.update_window(window, |_, window, cx| {
        window.click("filter-toggle", cx);
        window.render_frame(cx);
        assert_eq!(window.find("filter-column").value(), Some("id"));
        assert_eq!(window.find("filter-op").value(), Some("="));
        window.click("filter-column", cx);
        window.input("c_text", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.press("enter", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("filter-column").value(), Some("c_text"));
        assert_eq!(window.find("filter-op").value(), Some("contains"));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("filter-value", cx);
        window.input("plain", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle_rows(cx, window, "1 row");
    assert_eq!(reveal(cx, window, 0, 1), "1");
    assert_eq!(reveal(cx, window, 0, c_text), "plain text");
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find(("filter-chip", 0usize)).label(),
            Some("c_text contains plain")
        );
        assert!(
            window.try_find("filter-value").is_none(),
            "Enter applies and closes the editor"
        );
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.click(("filter-chip-remove", 0usize), cx)
    })
    .unwrap();
    settle_rows(cx, window, "3 rows");
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find(("filter-chip", 0usize)).is_none());
        assert!(
            window.try_find("filter-bar").is_none(),
            "the row goes with its last chip"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn typing_in_the_column_list_narrows_it_and_a_click_picks_the_column(cx: &mut TestAppContext) {
    column_search(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_typing_in_the_column_list_narrows_it_and_a_click_picks_the_column(
    cx: &mut TestAppContext,
) {
    column_search(cx, Store::MariaDb);
}

/// The column list of a condition keeps the columns whose name contains the
/// typed text, ignoring case, for tables with hundreds of columns.
fn column_search(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "type_matrix");
    settle_rows(cx, window, "3 rows");
    let (columns, matches): (Vec<&str>, &[&str]) = match store {
        Store::Postgres => (
            POSTGRES_TYPE_MATRIX.iter().map(|(name, _)| *name).collect(),
            &["c_text", "c_text_array"],
        ),
        Store::MariaDb => (
            MARIADB_TYPE_MATRIX.iter().map(|(name, _)| *name).collect(),
            &["c_text"],
        ),
    };
    let option = |name: &str| {
        let column = columns.iter().position(|column| *column == name).unwrap();
        ("filter-column-option", column)
    };

    cx.update_window(window, |_, window, cx| {
        window.click("filter-toggle", cx);
        window.render_frame(cx);
        window.click("filter-column", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(option("id")).is_some(),
            "the list opens on every column"
        );
        window.input("TEXT", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let shown: Vec<&str> = columns
            .iter()
            .copied()
            .filter(|name| window.try_find(option(name)).is_some())
            .collect();
        assert_eq!(shown, matches);
        window.click(option("c_text"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(option("c_text")).is_none(),
            "a pick closes the list"
        );
        assert_eq!(window.find("filter-column").value(), Some("c_text"));
        assert_eq!(window.find("filter-op").value(), Some("contains"));
        // The next open shows every column again, not the last search.
        window.click("filter-column", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(option("c_varchar")).is_some());
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("filter-op", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("IS NULL", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("filter-op-option:IS NULL").is_some(),
            "typing IS NULL should keep `IS NULL` visible"
        );
        assert!(
            window.try_find("filter-op-option:=").is_none(),
            "typing IS NULL should filter out `=`"
        );
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // There is no value to type, so the pick applies.
    settle_rows(cx, window, "1 row");
    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("filter-op").is_none());
        assert_eq!(
            window.find(("filter-chip", 0usize)).label(),
            Some("c_text IS NULL")
        );
        window.click(("filter-chip", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("filter-op").value(), Some("IS NULL"));
        assert!(
            window.try_find("filter-value").is_none(),
            "IS NULL hides the value input"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn quick_search_narrows_type_matrix_to_matching_text(cx: &mut TestAppContext) {
    quick_search(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_quick_search_narrows_type_matrix_to_matching_text(cx: &mut TestAppContext) {
    quick_search(cx, Store::MariaDb);
}

fn quick_search(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "type_matrix");
    settle_rows(cx, window, "3 rows");
    let c_text = c_text(store);

    // The string "NULL" in row 2 matches; the NULL in row 3 does not.
    cx.update_window(window, |_, window, cx| {
        window.click("grid-search", cx);
        window.input("null", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle_rows(cx, window, "1 row");
    assert_eq!(reveal(cx, window, 0, 1), "2");
    assert_eq!(reveal(cx, window, 0, c_text), "NULL");
    cx.update_window(window, |_, window, _| {
        assert!(
            window.within(cell_id(0, c_text)).try_find("null").is_none(),
            "the string NULL is text, not the token"
        );
    })
    .unwrap();

    // Clearing the box restores the table after the typing pause.
    cx.update_window(window, |_, window, cx| {
        window.click("grid-search", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        assert_eq!(window.find("grid-search").value(), Some(""));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "row-count"),
            "1 row",
            "the search waits for a pause"
        );
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_millis(400));
    settle_rows(cx, window, "3 rows");
}

#[gpui_kit::test]
fn a_bad_filter_value_shows_the_server_error_inline(cx: &mut TestAppContext) {
    bad_filter_value(cx, Store::Postgres);
}

/// MariaDB answers a bad value with a warning and goes on; the driver turns
/// the warning into the error.
#[gpui_kit::test]
fn mariadb_a_bad_filter_value_shows_the_server_error_inline(cx: &mut TestAppContext) {
    bad_filter_value(cx, Store::MariaDb);
}

fn bad_filter_value(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, "type_matrix");
    settle_rows(cx, window, "3 rows");

    // The editor starts on the first column, `id = …`. MariaDB reads
    // `id = 'abc'` on a primary key as a key that no row has, with no
    // warning, so there the filter goes on `c_int`.
    let column = match store {
        Store::Postgres => "id",
        Store::MariaDb => "c_int",
    };
    cx.update_window(window, |_, window, cx| window.click("filter-toggle", cx))
        .unwrap();
    if store == Store::MariaDb {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("filter-column", cx);
            window.input(column, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.press("enter", cx))
            .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("filter-value", cx);
        window.input("abc", cx);
        window.click("filter-apply", cx);
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("grid-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let error = window
            .find("grid-error")
            .label()
            .unwrap_or_default()
            .to_owned();
        assert!(error.contains("abc"), "error: {error}");
        // Nothing is estimating while the error stands, and no estimate
        // counts rows of the query that failed.
        assert!(window.try_find("row-count").is_none());
        let status = label(window, "grid-status");
        assert!(!status.contains("Rows"), "status: {status}");
        assert_eq!(
            window.find(("filter-chip", 0usize)).label(),
            Some(format!("{column} = abc").as_str())
        );
    })
    .unwrap();

    // Removing the condition clears the error and restores the rows.
    cx.update_window(window, |_, window, cx| {
        window.click(("filter-chip-remove", 0usize), cx)
    })
    .unwrap();
    settle_rows(cx, window, "3 rows");
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("grid-error").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn ctrl_c_copies_the_selected_cell(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), "type_matrix");
    settle_rows(cx, window, "3 rows");

    cx.update_window(window, |_, window, cx| {
        window.click(cell_id(0, 2), cx);
        window.press("ctrl-c", cx);
    })
    .unwrap();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("t".to_string())
    );
    // A NULL copies as empty text, not as the word.
    cx.update_window(window, |_, window, cx| {
        window.click(cell_id(2, 2), cx);
        window.press("ctrl-c", cx);
    })
    .unwrap();
    // GPUI reads an empty clipboard string as no text.
    let copied = cx.read_from_clipboard().expect("the cell was copied");
    assert_eq!(copied.text(), None);
}

/// F7: a click on the tab, or on the open table in the sidebar, left the
/// cell drawn as selected but took the keyboard away, so Ctrl C did nothing.
#[gpui_kit::test]
fn ctrl_c_copies_after_clicks_outside_the_grid(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), "type_matrix");
    settle_rows(cx, window, "3 rows");

    let copied_after = |cx: &mut TestAppContext, clicked: Option<&'static str>| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
        if let Some(id) = clicked {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click(gpui_kit::ElementId::from(id), cx);
            })
            .unwrap();
        }
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press("ctrl-c", cx);
        })
        .unwrap();
        cx.read_from_clipboard().and_then(|item| item.text())
    };

    cx.update_window(window, |_, window, cx| window.click(cell_id(0, 2), cx))
        .unwrap();
    assert_eq!(copied_after(cx, None).as_deref(), Some("t"));
    for clicked in ["tab:public.type_matrix", "table:public.type_matrix"] {
        assert_eq!(
            copied_after(cx, Some(clicked)).as_deref(),
            Some("t"),
            "after a click on {clicked}"
        );
    }

    // Another tab and back: the rows take the keyboard again.
    cx.update_window(window, |_, window, cx| window.press("ctrl-n", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        copied_after(cx, Some("tab:public.type_matrix")).as_deref(),
        Some("t"),
        "after coming back from a query tab"
    );

    // The row number stands for the row; it used to empty the clipboard.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(cell_id(0, 0), cx);
    })
    .unwrap();
    let row = copied_after(cx, None).expect("the row was copied");
    assert!(row.starts_with("1\tt\t"), "{row}");
}

/// 0.1.0 feedback: picking a table in the sidebar whose tab was scrolled out
/// of the tab strip made it active without bringing it into view.
#[gpui_kit::test]
fn picking_an_open_table_scrolls_its_tab_into_view(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, "type_matrix");
    let table_tab = "tab:public.type_matrix";
    for _ in 0..15 {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("new-query", cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    let in_view = |window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
        window.render_frame(cx);
        let strip = window.try_find("tab-strip").unwrap().bounds();
        let tab = window.try_find(table_tab).unwrap().bounds();
        tab.left() >= strip.left() && tab.right() <= strip.right()
    };
    common::settle(cx, window, LIVE_WAIT, |window, cx| {
        window.try_find("tab:Query 15").is_some() && !in_view(window, cx)
    });

    cx.update_window(window, |_, window, cx| {
        window.click("table:public.type_matrix", cx)
    })
    .unwrap();
    common::settle(cx, window, Duration::from_secs(5), in_view);
}
