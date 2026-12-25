//! The quick open palette runs commands: New query, New connection, Open
//! settings and the others in `app::commands` (`F4c`, palette actions).

use std::time::Duration;

use app::{shell::tabs::TabTarget, sql_editor::results::result_cell_id};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Focusable as _, Role, SharedString,
    TestAppContext,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionId, Secret},
};

use crate::{
    common::{self, label},
    sql_editor::{open_connected_query_tab, set_editor_sql},
};

const WAIT: Duration = Duration::from_secs(2);

#[cfg(target_os = "macos")]
const CTRL_P: &str = "cmd-p";
#[cfg(not(target_os = "macos"))]
const CTRL_P: &str = "ctrl-p";

#[cfg(target_os = "macos")]
const PRIMARY: &str = "Cmd";
#[cfg(not(target_os = "macos"))]
const PRIMARY: &str = "Ctrl";

fn action(id: &str) -> ElementId {
    ElementId::from(SharedString::from(format!("quick-open-row:action:{id}")))
}

fn options(window: &gpui_kit::Window) -> Vec<String> {
    window
        .find_all_by_role(Role::ListBoxOption)
        .into_iter()
        .filter_map(|row| row.label().map(str::to_owned))
        .collect()
}

fn selected(window: &gpui_kit::Window) -> Option<String> {
    window
        .find_all_by_role(Role::ListBoxOption)
        .into_iter()
        .find(|row| row.selected() == Some(true))
        .and_then(|row| row.label().map(str::to_owned))
}

/// Opens the palette with `Ctrl P` and types `query`.
fn open_palette(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press(CTRL_P, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open-input").is_some()
    });
    if !query.is_empty() {
        cx.update_window(window, |_, window, cx| window.input(query, cx))
            .unwrap();
    }
}

/// Opens the palette, types `query`, waits for the row of command `id`,
/// and presses Enter.
fn run_from_palette(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str, id: &str) {
    open_palette(cx, window, query);
    let row = action(id);
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(row.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            selected(window).as_deref(),
            Some(common::label(window, row.clone()).as_str()),
            "typing {query:?} selects the command first"
        );
        window.press("enter", cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_palette_opens_settings_and_a_new_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    open_palette(cx, window, "");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(action("open-settings")).is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("quick-open-input").placeholder(),
            Some("Open a table or key, or run an action")
        );
        assert_eq!(
            options(window),
            vec![
                "New connection".to_owned(),
                format!("Open settings · {PRIMARY} ,")
            ]
        );
        assert_eq!(selected(window).as_deref(), Some("New connection"));
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| window.input("new query", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open-empty").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find(action("new-query")).is_none());
        window.press("enter", cx);
        window.press("escape", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });

    run_from_palette(cx, window, "settings", "open-settings");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_none() && window.try_find("settings-dialog").is_some()
    });
    cx.update_window(window, |_, window, cx| window.press("escape", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });

    run_from_palette(cx, window, "new connection", "new-connection");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_none() && window.try_find("field-name").is_some()
    });
    cx.update_window(window, |_, window, cx| window.press("escape", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });
}

#[gpui_kit::test]
fn palette_commands_follow_the_connection_and_the_active_tab(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let id = ConnectionId::new("c-pg");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "Dev Postgres".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: common::Store::Postgres.config(),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-pg", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("table:public.big_table").is_some()
    });

    // Nothing typed: the commands come first, the active connection named.
    open_palette(cx, window, "");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(action("new-query")).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        let rows = options(window);
        assert_eq!(
            rows[..5],
            [
                format!("New query · Dev Postgres · {PRIMARY} N"),
                "New table · Dev Postgres".to_owned(),
                "Disconnect · Dev Postgres".to_owned(),
                "New connection".to_owned(),
                format!("Open settings · {PRIMARY} ,"),
            ]
        );
        assert_eq!(selected(window).as_deref(), Some(rows[0].as_str()));
        for unavailable in [
            "run-query",
            "run-script",
            "refresh-tab",
            "close-tab",
            "connect",
        ] {
            assert!(
                window.try_find(action(unavailable)).is_none(),
                "{unavailable} is offered without its tab or state"
            );
        }
        window.press("escape", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });

    run_from_palette(cx, window, "new query", "new-query");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none()
            && window.try_find("tab:Query 1").is_some()
            && label(window, "sql-status") == "Ready"
    });

    let editor = cx.read(|cx| {
        fixture
            .shell
            .read(cx)
            .active_sql_editor()
            .expect("Query 1 is the active tab")
    });
    set_editor_sql(cx, window, &editor, "SELECT 41 + 1 AS answer");
    run_from_palette(cx, window, "run query", "run-query");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "42"
    });

    run_from_palette(cx, window, "close tab", "close-tab");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_none() && window.try_find("tab:Query 1").is_none()
    });

    run_from_palette(cx, window, "disconnect", "disconnect");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("table:public.big_table").is_none()
    });
    open_palette(cx, window, "");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(action("connect")).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find(action("new-query")).is_none());
        assert!(window.try_find(action("disconnect")).is_none());
        window.press("escape", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });

    run_from_palette(cx, window, "connect", "connect");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("table:public.big_table").is_some()
    });

    run_from_palette(cx, window, "new table", "new-table");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none()
            && window.try_find("tab:New table").is_some()
            && window.try_find("structure-table-name").is_some()
    });
    // The New table name box has keyboard focus right away, without clicking.
    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            window.find("structure-table-name").focused(),
            Some(true),
            "New table name box should be focused on open"
        );
        window.input("orders_focus_check", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.find("structure-table-name").value() == Some("orders_focus_check")
    });
    let tabs = cx.read(|cx| fixture.shell.read(cx).tab_targets());
    assert_eq!(
        tabs,
        vec![TabTarget::NewTable {
            connection: id,
            schema: "public".into(),
            number: 1,
        }]
    );
}

#[gpui_kit::test]
fn tab_shortcuts_cycle_close_and_reopen_closed_tabs(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, editor) = open_connected_query_tab(cx, dir.path(), common::Store::Postgres);
    let window = fixture.window;
    let close_key = if cfg!(target_os = "macos") {
        "cmd-w"
    } else {
        "ctrl-w"
    };
    let reopen_key = if cfg!(target_os = "macos") {
        "cmd-shift-t"
    } else {
        "ctrl-shift-t"
    };

    // Type SQL in Query 1, then open a table tab so two tabs exist.
    cx.update_window(window, |_, window, cx| {
        let input = editor.read(cx).editor().clone();
        input.update(cx, |input, cx| {
            input.set_value("SELECT 42;", window, cx);
        });
        window.click("table:public.type_matrix", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, cx| {
        window.try_find("tab:public.type_matrix").is_some()
            && fixture.shell.read(cx).active_table_browser().is_some()
    });
    assert!(
        cx.read(|cx| fixture.shell.read(cx).breadcrumb(cx))
            .iter()
            .any(|part| part.contains("type_matrix"))
    );

    // Ctrl+Tab wraps from type_matrix back to Query 1; Ctrl+Shift+Tab returns.
    cx.update_window(window, |_, window, cx| window.press("ctrl-tab", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |_, cx| {
        fixture.shell.read(cx).active_sql_editor().is_some()
    });
    cx.update_window(window, |_, window, cx| window.press("ctrl-shift-tab", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |_, cx| {
        fixture.shell.read(cx).active_table_browser().is_some()
    });

    // Switch to Query 1, close it with Ctrl/Cmd+W, then reopen it with Ctrl/Cmd+Shift+T.
    cx.update_window(window, |_, window, cx| window.press("ctrl-tab", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |_, cx| {
        fixture.shell.read(cx).active_sql_editor().is_some()
    });
    cx.update_window(window, |_, window, cx| window.press(close_key, cx))
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("tab:Query 1").is_none()
    });
    cx.update_window(window, |_, window, cx| window.press(reopen_key, cx))
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("tab:Query 1").is_some()
    });
    let restored_sql = cx.read(|cx| {
        fixture
            .shell
            .read(cx)
            .active_sql_editor()
            .expect("reopened query tab is active")
            .read(cx)
            .editor()
            .read(cx)
            .text()
            .to_string()
    });
    assert_eq!(restored_sql, "SELECT 42;");
}

#[gpui_kit::test]
fn ctrl_p_works_after_the_tab_with_the_keyboard_closes(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let (fixture, editor) = open_connected_query_tab(cx, dir.path(), common::Store::Postgres);
    let window = fixture.window;
    cx.update_window(window, |_, window, cx| {
        let input = editor.read(cx).editor().read(cx).focus_handle(cx);
        assert!(input.is_focused(window), "a new query has the keyboard");
        window.click("tab-close:Query 1", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("tab:Query 1").is_none()
    });

    open_palette(cx, window, "");
}
