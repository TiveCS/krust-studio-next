//! P12: a connection's open tabs, with the SQL typed in its editor tabs,
//! come back after a disconnect and after a restart.

use std::{path::Path, time::Duration};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, SharedString, TestAppContext,
    test::TestWindowExt as _,
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionId, Secret},
    redis::RedisKey,
    workspace::{SavedTab, Workspace},
};

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell, label, live, settle},
    redis::{RedisKeyGuard, dev_redis_driver, open_redis_connection, unique_prefix},
    sql_editor::{open_connected_query_tab, type_into_editor},
};

/// Runs one step in the window, then lets the app settle.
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

/// Right-clicks `target`, then clicks the menu item labelled `item`.
fn menu(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    target: impl Into<ElementId>,
    item: &str,
) {
    let target = target.into();
    step(cx, window, |window, cx| window.right_click(target, cx));
    step(cx, window, |window, cx| {
        let found = window.within("popup-menu").find_by_label(item);
        let id = found.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

fn tab_id(path: &str) -> ElementId {
    ElementId::from(SharedString::from(format!("tab:{path}")))
}

fn titles(cx: &mut TestAppContext, fixture: &Fixture) -> Vec<String> {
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

/// Waits until the shell shows `count` tabs.
fn settle_tabs(cx: &mut TestAppContext, fixture: &Fixture, count: usize) {
    let shell = fixture.shell.clone();
    settle(cx, fixture.window, LIVE_WAIT, |_, cx| {
        shell.read(cx).tab_targets().len() == count
    });
}

fn is_active(cx: &mut TestAppContext, window: AnyWindowHandle, path: &str) -> bool {
    cx.update_window(window, |_, window, _| {
        window.find(tab_id(path)).selected() == Some(true)
    })
    .unwrap()
}

/// The SQL in the active query tab.
fn active_sql(cx: &mut TestAppContext, fixture: &Fixture) -> String {
    cx.read(|cx| {
        let editor = fixture
            .shell
            .read(cx)
            .active_sql_editor()
            .expect("a query tab is active");
        editor.read(cx).editor().read(cx).text().to_string()
    })
}

fn type_sql(cx: &mut TestAppContext, fixture: &Fixture, sql: &str) {
    let editor = cx
        .read(|cx| fixture.shell.read(cx).active_sql_editor())
        .expect("a query tab is active");
    type_into_editor(cx, fixture.window, &editor, sql);
}

fn disconnect_and_connect(cx: &mut TestAppContext, fixture: &Fixture) {
    let window = fixture.window;
    step(cx, window, |window, cx| window.click("disconnect", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("connect").is_some()
    });
    assert!(
        titles(cx, fixture).is_empty(),
        "a disconnect closes the tabs"
    );
    step(cx, window, |window, cx| window.click("connect", cx));
}

/// Opens krust again on the config folder `dir`, as after a restart: the
/// connection comes from `connections.json` and its password from the
/// keychain, which tests keep in memory. The window before is gone without
/// being closed, as when krust is killed.
fn restart(cx: &mut TestAppContext, before: Fixture, dir: &Path, id: &str) -> Fixture {
    cx.update_window(before.window, |_, window, _| window.remove_window())
        .unwrap();
    drop(before);
    cx.run_until_parked();
    let fixture = common::open(cx, dir);
    let id = ConnectionId::new(id);
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            let connection = connections
                .get(&id)
                .cloned()
                .expect("connections.json keeps the connection");
            connections.save(
                connection,
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    let rail = SharedString::from(format!("rail:{}", id.as_str()));
    step(cx, fixture.window, |window, cx| window.click(rail, cx));
    fixture
}

#[gpui_kit::test]
fn tabs_and_unsaved_sql_come_back_after_a_reconnect(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create(
        "p12_ws",
        "id int PRIMARY KEY",
        "INSERT INTO {table} VALUES (1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;
    let table_tab = format!("public.{}", scratch.name);

    step(cx, window, |window, cx| window.click("new-query", cx));
    type_sql(cx, &fixture, "SELECT 42 AS draft");
    // The table tab, not the last one, is active as the connection closes.
    step(cx, window, |window, cx| {
        window.click(tab_id(&table_tab), cx)
    });

    disconnect_and_connect(cx, &fixture);
    settle_tabs(cx, &fixture, 2);
    assert_eq!(titles(cx, &fixture), [scratch.name.as_str(), "Query 1"]);
    assert!(is_active(cx, window, &table_tab), "the same tab is active");
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 1).as_deref() == Some("1")
    });
    // The keyboard reaches the window's shortcuts at once.
    step(cx, window, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(
        titles(cx, &fixture),
        [scratch.name.as_str(), "Query 1", "Query 2"]
    );
    step(cx, window, |window, cx| window.click(tab_id("Query 1"), cx));
    assert_eq!(active_sql(cx, &fixture), "SELECT 42 AS draft");
}

#[gpui_kit::test]
fn tabs_and_unsaved_sql_come_back_after_a_restart(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, _) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    type_sql(cx, &fixture, "SELECT 42 AS draft");
    // Typing saves once it pauses.
    cx.executor().advance_clock(Duration::from_millis(1100));
    cx.run_until_parked();

    let fixture = restart(cx, fixture, dir.path(), "c-local-dev");
    settle_tabs(cx, &fixture, 1);
    assert_eq!(titles(cx, &fixture), ["Query 1"]);
    assert_eq!(active_sql(cx, &fixture), "SELECT 42 AS draft");

    // A new query does not reuse the restored tab's number.
    step(cx, fixture.window, |window, cx| {
        window.click("new-query", cx)
    });
    assert_eq!(titles(cx, &fixture), ["Query 1", "Query 2"]);
    type_sql(cx, &fixture, "SELECT 7 AS later");

    // Closing the window saves SQL typed just before, without the pause.
    let mut visual = gpui_kit::VisualTestContext::from_window(fixture.window, cx);
    assert!(visual.simulate_close());
    let fixture = restart(cx, fixture, dir.path(), "c-local-dev");
    settle_tabs(cx, &fixture, 2);
    assert_eq!(titles(cx, &fixture), ["Query 1", "Query 2"]);
    assert!(is_active(cx, fixture.window, "Query 2"));
    assert_eq!(active_sql(cx, &fixture), "SELECT 7 AS later");
    step(cx, fixture.window, |window, cx| {
        window.click(tab_id("Query 1"), cx)
    });
    assert_eq!(active_sql(cx, &fixture), "SELECT 42 AS draft");
}

#[gpui_kit::test]
fn a_closed_tab_does_not_come_back(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create(
        "p12_ws",
        "id int PRIMARY KEY",
        "INSERT INTO {table} VALUES (1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;
    let table_tab = format!("public.{}", scratch.name);
    step(cx, window, |window, cx| window.click("new-query", cx));
    step(cx, window, |window, cx| window.click("new-query", cx));
    assert_eq!(
        titles(cx, &fixture),
        [scratch.name.as_str(), "Query 1", "Query 2"]
    );

    // One tab with its close button, one with "Close tabs to the right".
    step(cx, window, |window, cx| {
        window.click("tab-close:Query 2", cx)
    });
    menu(cx, window, tab_id(&table_tab), "Close tabs to the right");
    assert_eq!(titles(cx, &fixture), [scratch.name.as_str()]);

    disconnect_and_connect(cx, &fixture);
    settle_tabs(cx, &fixture, 1);
    assert_eq!(titles(cx, &fixture), [scratch.name.as_str()]);

    // A close is saved at once, so it holds after a restart too.
    step(cx, window, |window, cx| {
        window.click(format!("tab-close:{table_tab}"), cx)
    });
    assert!(titles(cx, &fixture).is_empty());
    let fixture = restart(cx, fixture, dir.path(), "c-local-dev");
    settle(cx, fixture.window, LIVE_WAIT, |window, _| {
        window.try_find("welcome-new-query").is_some()
    });
    assert!(titles(cx, &fixture).is_empty());
}

#[gpui_kit::test]
fn a_redis_key_tab_and_the_console_come_back(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let prefix = unique_prefix("p12");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();
    // Not UTF-8, so the saved key must keep its bytes (F1b).
    let mut bytes = prefix.as_bytes().to_vec();
    bytes.extend_from_slice(&[0xff, 0xfe]);
    let key: RedisKey = guard.track(0, bytes);
    {
        let (driver, key) = (dev_redis_driver(0), key.clone());
        common::block(async move { driver.set_string(&key, "kept", false).await.unwrap() });
    }

    let dir = tempfile::tempdir().unwrap();
    let (fixture, window) = open_redis_connection(cx, dir.path(), false);
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.input(&format!("{prefix}*"), cx);
        window.press("enter", cx);
    });
    let folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder_id.clone(), cx));
    let key_id = ElementId::from(SharedString::from(format!("redis-key:{key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(key_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(key_id.clone(), cx));
    step(cx, window, |window, cx| window.click("redis-console", cx));
    let key_tab = format!("db0:{key}");
    step(cx, window, |window, cx| window.click(tab_id(&key_tab), cx));
    assert_eq!(titles(cx, &fixture), [key.to_string().as_str(), "Console"]);

    disconnect_and_connect(cx, &fixture);
    settle_tabs(cx, &fixture, 2);
    assert_eq!(titles(cx, &fixture), [key.to_string().as_str(), "Console"]);
    assert!(is_active(cx, window, &key_tab));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "String"
    });
}

#[gpui_kit::test]
fn a_saved_table_that_is_gone_opens_with_its_error(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create(
        "p12_gone",
        "id int PRIMARY KEY",
        "INSERT INTO {table} VALUES (1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    scratch.run("DROP TABLE {table}");

    disconnect_and_connect(cx, &fixture);
    settle_tabs(cx, &fixture, 1);
    assert_eq!(titles(cx, &fixture), [scratch.name.as_str()]);
    settle(cx, fixture.window, LIVE_WAIT, |window, _| {
        window.try_find("table-error").is_some() || window.try_find("grid-error").is_some()
    });
}

#[gpui_kit::test]
fn deleting_a_connection_deletes_its_saved_tabs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let id = ConnectionId::new("c-gone");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "gone".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: Store::Postgres.config(),
                },
                PasswordChange::Keep,
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    // Tabs saved by an earlier run.
    let saved = Workspace {
        tabs: vec![SavedTab::Query {
            number: 1,
            sql: "SELECT 1".into(),
        }],
        active: Some(0),
    };
    saved.save(dir.path(), &id).unwrap();
    assert_eq!(Workspace::load(dir.path(), &id), saved);

    menu(cx, fixture.window, "rail:c-gone", "Delete");
    step(cx, fixture.window, |window, cx| {
        window.click("discard-confirm", cx)
    });
    assert!(cx.read(|cx| fixture.state.connections.read(cx).get(&id).is_none()));
    assert!(!dir.path().join("workspace").join("c-gone.json").exists());
}
