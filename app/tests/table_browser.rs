//! The table browser against the dev Postgres in `dev/compose.yaml`, driven
//! through the real window with pointer and keyboard input. Every test here
//! is live: it runs when `KRUST_LIVE=1`.

mod common;

use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, ScrollDelta, SharedString, TestAppContext, Window,
    point, px, test::TestWindowExt as _,
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, SqlConfig, TlsMode},
};

const LIVE_WAIT: Duration = Duration::from_secs(20);

/// Table column of each `type_matrix` column; column 0 is the row number.
/// The values are the server's text with `TimeZone` UTC, as the `P1`
/// conformance suite expects them, for rows 1, 2 and 3.
#[rustfmt::skip]
const TYPE_MATRIX: [(&str, [Option<&str>; 3]); 24] = [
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

fn cell_id(row: usize, col: usize) -> ElementId {
    ElementId::from(("table-cell", ((row as u64) << 32) | col as u64))
}

/// The text a cell shows, when it is on screen.
fn cell(window: &Window, row: usize, col: usize) -> Option<String> {
    window
        .try_find(cell_id(row, col))
        .and_then(|cell| cell.label().map(str::to_owned))
}

fn label(window: &Window, id: &'static str) -> String {
    window
        .try_find(id)
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

/// Opens the main window with a connection to the dev Postgres, connects,
/// and opens `table` from the object tree.
fn open_table(cx: &mut TestAppContext, dir: &std::path::Path, table: &str) -> AnyWindowHandle {
    let fixture = common::open(cx, dir);
    let window = fixture.window;
    let id = ConnectionId::new("c-local-dev");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "local-dev".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: ConnectionConfig::Postgres(SqlConfig {
                        host: "127.0.0.1".into(),
                        port: 15432,
                        user: "krust".into(),
                        database: Some("krust".into()),
                        tls: TlsMode::Prefer,
                        ssh: None,
                    }),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-local-dev", cx);
    })
    .unwrap();
    let item = ElementId::from(SharedString::from(format!("table:public.{table}")));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(item.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| window.click(item, cx))
        .unwrap();
    // A cell has a label once its page has loaded.
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 1).is_some()
    });
    window
}

#[gpui_kit::test]
fn type_matrix_shows_every_seed_value_and_null_as_a_token(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), "type_matrix");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });

    // Scroll right across the 24 columns, reading the cells on screen.
    let mut seen = vec![[const { None::<String> }; 3]; TYPE_MATRIX.len()];
    let mut nulls = vec![[false; 3]; TYPE_MATRIX.len()];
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

    for (col, (name, values)) in TYPE_MATRIX.iter().enumerate() {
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
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), "big_table");
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "row-count"), "~1,000,000 rows");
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
}

/// Table column of `c_text` in `type_matrix`.
const C_TEXT: usize = 9;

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
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), "type_matrix");
    settle_rows(cx, window, "3 rows");

    // Sort by `c_integer`. Postgres sorts NULL as the largest value: last
    // ascending, first descending.
    let header = ("th", 4usize);
    let expect = |order: [Option<&str>; 3], cx: &mut TestAppContext| {
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            (0..3).all(|row| cell(window, row, 4).as_deref() == order[row].or(Some("NULL")))
        });
    };
    cx.update_window(window, |_, window, cx| window.click(header, cx))
        .unwrap();
    expect([Some("42"), Some("2147483647"), None], cx);
    cx.update_window(window, |_, window, cx| window.click(header, cx))
        .unwrap();
    expect([None, Some("2147483647"), Some("42")], cx);
    cx.update_window(window, |_, window, cx| {
        assert_eq!(cell(window, 0, 1).as_deref(), Some("3"));
        window.click(header, cx);
    })
    .unwrap();
    // Off: the primary key orders the rows again.
    expect([Some("42"), Some("2147483647"), None], cx);
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, 1).as_deref(), Some("1"));
        assert_eq!(cell(window, 2, 1).as_deref(), Some("3"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_filter_built_from_menus_narrows_the_rows_and_its_chip_clears_it(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), "type_matrix");
    settle_rows(cx, window, "3 rows");

    // Filter > column c_text > operator "contains" > value "plain".
    cx.update_window(window, |_, window, cx| {
        window.click("filter-toggle", cx);
        window.click(("filter-column", 0usize), cx);
        window.within("popup-menu").find_by_label("c_text");
        window.within("popup-menu").click(C_TEXT - 1, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find(("filter-column", 0usize)).label(),
            Some("c_text")
        );
        window.click(("filter-op", 0usize), cx);
        window.within("popup-menu").find_by_label("contains");
        window.within("popup-menu").click(0usize, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(("filter-value", 0usize), cx);
        window.input("plain", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle_rows(cx, window, "1 row");
    assert_eq!(reveal(cx, window, 0, 1), "1");
    assert_eq!(reveal(cx, window, 0, C_TEXT), "plain text");
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find(("filter-chip", 0usize)).label(),
            Some("c_text contains plain")
        );
        assert!(
            window.try_find(("filter-value", 0usize)).is_none(),
            "Enter applies and closes the builder"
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn quick_search_narrows_type_matrix_to_matching_text(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), "type_matrix");
    settle_rows(cx, window, "3 rows");

    // The string "NULL" in row 2 matches; the NULL in row 3 does not.
    cx.update_window(window, |_, window, cx| {
        window.click("grid-search", cx);
        window.input("null", cx);
        window.press("enter", cx);
    })
    .unwrap();
    settle_rows(cx, window, "1 row");
    assert_eq!(reveal(cx, window, 0, 1), "2");
    assert_eq!(reveal(cx, window, 0, C_TEXT), "NULL");
    cx.update_window(window, |_, window, _| {
        assert!(
            window.within(cell_id(0, C_TEXT)).try_find("null").is_none(),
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
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), "type_matrix");
    settle_rows(cx, window, "3 rows");

    // The builder starts on the first column, `id = …`.
    cx.update_window(window, |_, window, cx| {
        window.click("filter-toggle", cx);
        window.click(("filter-value", 0usize), cx);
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
        // Nothing is estimating while the error stands.
        assert!(window.try_find("row-count").is_none());
        assert_eq!(
            window.find(("filter-chip", 0usize)).label(),
            Some("id = abc")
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
    let window = open_table(cx, dir.path(), "type_matrix");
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
