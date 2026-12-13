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
