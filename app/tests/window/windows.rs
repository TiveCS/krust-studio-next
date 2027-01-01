//! `P3c`: a tab moves to a window of its own, live. Both windows work on the
//! same connections, and no way to close either one loses edits unasked.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use app::{shell::Shell, sql_editor::SqlEditor};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, MouseButton, SharedString, TestAppContext,
    VisualTestContext, point, px,
    test::{TestEventExt as _, TestWindowExt as _},
};
use krust_core::{
    model::{ConnectionConfig, ConnectionId, SqlConfig, SshAuth, SshTunnel},
    redis::{RedisDriver, RedisKey, RedisValue},
    workspace::{SavedTab, Workspace, window_dir},
};

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell, cell_id, label, live, settle},
    panes::{click_below, drag, menu, open_queries, release, step, strips, tab_id},
    redis::{
        RedisKeyGuard, dev_redis_config, dev_redis_driver, open_redis_connection, unique_prefix,
    },
    sql_editor::{open_connected_query_tab, set_editor_sql, type_into_editor},
    structure,
};

pub(crate) struct Popped {
    pub window: AnyWindowHandle,
    pub shell: Entity<Shell>,
}

/// The windows besides the main one, once `count` of them are open.
fn popped(cx: &mut TestAppContext, fixture: &Fixture, count: usize) -> Vec<Popped> {
    cx.run_until_parked();
    let open: Vec<Popped> = cx.read(|cx| {
        fixture.state.windows.read(cx).open()[1..]
            .iter()
            .map(|open| Popped {
                window: open.handle,
                shell: open.shell().expect("the window is open"),
            })
            .collect()
    });
    assert_eq!(open.len(), count, "windows besides the main one");
    for popped in &open {
        VisualTestContext::from_window(popped.window, cx).simulate_accessibility_activation();
    }
    open
}

pub(crate) fn popped_one(cx: &mut TestAppContext, fixture: &Fixture) -> Popped {
    popped(cx, fixture, 1).remove(0)
}

/// Clicks the window's close button, and returns whether the window closed.
fn close(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    let closes = VisualTestContext::from_window(window, cx).simulate_close();
    if closes {
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
    cx.run_until_parked();
    closes
}

fn is_open(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, _, _| ()).is_ok()
}

fn is_front(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, window, _| window.is_window_active())
        .unwrap()
}

fn editor_of(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<SqlEditor> {
    cx.read(|cx| shell.read(cx).active_sql_editor())
        .expect("a query tab is active")
}

fn sql_of(cx: &mut TestAppContext, shell: &Entity<Shell>) -> String {
    let editor = editor_of(cx, shell);
    cx.read(|cx| editor.read(cx).editor().read(cx).value().to_string())
}

/// Changes the `note` in the first row, and leaves the edit pending.
fn edit_first_note(cx: &mut TestAppContext, window: AnyWindowHandle, value: &str) {
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx)
    });
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.input(value, cx);
        window.press("enter", cx);
    });
}

fn notes(prefix: &str) -> Scratch {
    Scratch::create(
        prefix,
        "id int PRIMARY KEY, note text",
        "INSERT INTO {table} VALUES (1, 'one'), (2, 'two')",
    )
}

/// The live test of the plan: a MariaDB tab and a Redis tab in two panes,
/// then the Redis tab in a window of its own, on one connection each.
#[gpui_kit::test]
fn a_redis_tab_moves_to_a_new_window_and_both_windows_keep_working(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create_in(
        Store::MariaDb,
        "p3c_maria",
        "id int PRIMARY KEY, note varchar(40)",
        "INSERT INTO {table} VALUES (1, 'one'), (2, 'two')",
    );
    let mut guard = RedisKeyGuard::new();
    let key = guard.track(0, format!("{}greeting", unique_prefix("p3c")));
    let redis = dev_redis_driver(0);
    common::block({
        let (redis, key) = (redis.clone(), key.clone());
        async move { redis.set_string(&key, "hello", false).await.unwrap() }
    });

    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::MariaDb, &scratch.name, false);
    let main = fixture.window;
    let cache = ConnectionId::new("c-cache");
    common::save_connection(
        cx,
        &fixture,
        "c-cache",
        "cache",
        ConnectionConfig::Redis(dev_redis_config(0)),
    );
    step(cx, main, |window, cx| window.click("rail:c-cache", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find("redis-pattern").is_some()
    });
    step(cx, main, |window, cx| {
        window.click("redis-pattern", cx);
        window.input(key.as_text().unwrap(), cx);
        window.press("enter", cx);
    });
    let prefix = key.as_text().unwrap().trim_end_matches(":greeting");
    let folder = ElementId::from(SharedString::from(format!("redis-folder:{prefix}")));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(folder.clone()).is_some()
    });
    step(cx, main, |window, cx| window.click(folder, cx));
    let row = ElementId::from(SharedString::from(format!("redis-key:{key}")));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(row.clone()).is_some()
    });
    step(cx, main, |window, cx| window.click(row, cx));
    step(cx, main, |window, cx| window.press("ctrl-\\", cx));
    assert_eq!(
        strips(cx, main),
        [format!("{}*", scratch.name), format!("{key}*!")]
    );

    let before = cx.read(|cx| fixture.state.sessions.read(cx).redis(&cache).unwrap());
    let tab = tab_id(&format!("db0:{key}"));
    menu(cx, main, tab.clone(), "Move to new window");
    let second = popped_one(cx, &fixture);
    assert_eq!(strips(cx, main), [format!("{}*!", scratch.name)]);
    assert_eq!(strips(cx, second.window), [format!("{key}*!")]);
    cx.update_window(second.window, |_, window, _| {
        assert_eq!(label(window, "window-label"), "Window 2");
        assert!(label(window, "status-connection").contains("cache"));
        assert_eq!(label(window, "redis-string-value"), "hello");
    })
    .unwrap();
    assert!(is_front(cx, second.window));

    // Each window saves through its own tab.
    step(cx, second.window, |window, cx| {
        window.click("redis-string-value", cx);
        window.press("ctrl-a", cx);
        window.input("from window 2", cx);
        window.click("redis-string-save", cx);
    });
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-status") == "Saved value"
    });
    let saved = common::block(async move { redis.inspect(&key).await.unwrap().unwrap() });
    assert_eq!(saved.value, RedisValue::String("from window 2".into()));

    edit_first_note(cx, main, "from main");
    step(cx, main, |window, cx| window.press("ctrl-s", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window
            .try_find("review-apply")
            .is_some_and(|apply| apply.disabled() != Some(true))
    });
    step(cx, main, |window, cx| window.click("review-apply", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find("review-apply").is_none()
    });
    assert_eq!(scratch.rows("note", "id")[0], [Some("from main".into())]);

    // One session each: the window opened no connection of its own.
    let after = cx.read(|cx| fixture.state.sessions.read(cx).redis(&cache).unwrap());
    assert!(Arc::ptr_eq(&before, &after));
}

#[gpui_kit::test]
fn a_running_query_its_sql_and_undo_go_with_the_tab(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, editor) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    let main = fixture.window;
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    step(cx, main, |window, cx| window.click(tab_id("Query 1"), cx));
    set_editor_sql(cx, main, &editor, "SELECT 'moved' AS v FROM pg_sleep(1)");
    step(cx, main, |window, cx| window.press("ctrl-enter", cx));
    assert!(!cx.read(|cx| editor.read(cx).can_run()), "the query runs");

    menu(cx, main, tab_id("Query 1"), "Move to new window");
    let second = popped_one(cx, &fixture);
    assert_eq!(strips(cx, main), ["Query 2*!"]);
    assert_eq!(editor_of(cx, &second.shell), editor, "the same live view");
    let value = app::sql_editor::results::result_cell_id(0, 0);
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        label(window, value.clone()) == "moved"
    });

    // Undo reaches back past the move, and the shortcuts act here.
    type_into_editor(cx, second.window, &editor, " , 2");
    step(cx, second.window, |window, cx| window.press("ctrl-z", cx));
    assert_eq!(
        sql_of(cx, &second.shell),
        "SELECT 'moved' AS v FROM pg_sleep(1)"
    );
    // A new query here does not take a number that the main window uses.
    step(cx, second.window, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(strips(cx, second.window), ["Query 1 Query 3*!"]);
    assert_eq!(strips(cx, main), ["Query 2*!"]);
}

#[gpui_kit::test]
fn a_query_that_ends_behind_another_tab_after_the_move_is_not_lost(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let main = fixture.window;
    menu(cx, main, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let editor = editor_of(cx, &second.shell);
    set_editor_sql(
        cx,
        second.window,
        &editor,
        "SELECT 'late' AS v FROM pg_sleep(1)",
    );
    step(cx, second.window, |window, cx| {
        window.press("ctrl-enter", cx)
    });
    step(cx, second.window, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(strips(cx, second.window), ["Query 2 Query 3*!"]);

    cx.update_window(second.window, |_, window, cx| {
        window.click("back-to-main", cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!is_open(cx, second.window));
    popped(cx, &fixture, 0);
    assert_eq!(strips(cx, main), ["Query 1 Query 2 Query 3*!"]);
    assert!(is_front(cx, main));
    assert!(!cx.read(|cx| editor.read(cx).can_run()), "the query runs");

    // The main window never drew this tab, and the window that did is gone.
    settle(cx, main, LIVE_WAIT, |_, cx| editor.read(cx).can_run());
    step(cx, main, |window, cx| window.click(tab_id("Query 2"), cx));
    let value = app::sql_editor::results::result_cell_id(0, 0);
    cx.update_window(main, |_, window, _| {
        assert_eq!(label(window, value), "late")
    })
    .unwrap();
}

#[gpui_kit::test]
fn pending_edits_move_along_and_closing_the_window_asks(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = notes("p3c_move");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let main = fixture.window;
    let table = format!("public.{}", scratch.name);
    edit_first_note(cx, main, "pending");
    // A drafted column in Structure counts as an edit too.
    step(cx, main, |window, cx| window.click("view-structure", cx));
    step(cx, main, |window, cx| {
        window.click("structure-add-column", cx)
    });
    step(cx, main, |window, cx| window.press("escape", cx));
    step(cx, main, |window, cx| window.click("view-data", cx));
    step(cx, main, |window, cx| window.click("new-query", cx));

    menu(cx, main, tab_id(&table), "Move to new window");
    let second = popped_one(cx, &fixture);
    let edits = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let browser = second.shell.read(cx).active_table_browser().unwrap();
            browser.read(cx).pending_edits(cx)
        })
    };
    assert_eq!(edits(cx), 2);
    cx.update_window(second.window, |_, window, _| {
        assert_eq!(cell(window, 0, 2).as_deref(), Some("pending"));
    })
    .unwrap();

    // The close button asks. Cancel keeps the window and the edits.
    assert!(!close(cx, second.window));
    step(cx, second.window, |window, cx| {
        assert_eq!(label(window, "discard-dialog"), "Discard 2 changes?");
        window.click("discard-cancel", cx);
    });
    assert!(is_open(cx, second.window));
    assert_eq!(edits(cx), 2);

    // Closing krust asks for the edits in every window.
    assert!(!close(cx, main));
    step(cx, main, |window, cx| {
        assert_eq!(label(window, "discard-dialog"), "Discard 2 changes?");
        window.click("discard-cancel", cx);
    });

    // Discard closes this window only.
    assert!(!close(cx, second.window));
    cx.update_window(second.window, |_, window, cx| {
        window.render_frame(cx);
        window.click("discard-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!is_open(cx, second.window));
    assert_eq!(strips(cx, main), ["Query 1*!"]);

    // Its tab is a closed tab like any other.
    step(cx, main, |window, cx| window.press("ctrl-shift-t", cx));
    assert_eq!(strips(cx, main), [format!("Query 1 {}*!", scratch.name)]);
    assert_eq!(scratch.rows("note", "id")[0], [Some("one".into())]);
}

#[gpui_kit::test]
fn a_tab_dropped_outside_the_window_opens_its_own(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let main = fixture.window;
    let at = drag(cx, main, "Query 1", |window| {
        point(window.viewport_size().width + px(80.), px(300.))
    });
    release(cx, main, at);
    let second = popped_one(cx, &fixture);
    assert_eq!(strips(cx, main), ["Query 2*!"]);
    assert_eq!(strips(cx, second.window), ["Query 1*!"]);

    // Escape on the way out keeps it.
    let at = drag(cx, main, "Query 2", |window| {
        point(window.viewport_size().width + px(80.), px(300.))
    });
    step(cx, main, |window, cx| window.press("escape", cx));
    release(cx, main, at);
    popped(cx, &fixture, 1);
    assert_eq!(strips(cx, main), ["Query 2*!"]);
}

#[gpui_kit::test]
fn opening_what_another_window_has_goes_to_that_window(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = notes("p3c_goto");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let main = fixture.window;
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    menu(
        cx,
        main,
        tab_id(&format!("public.{}", scratch.name)),
        "Move to new window",
    );
    let second = popped_one(cx, &fixture);
    step(cx, second.window, |window, cx| window.press("ctrl-n", cx));
    cx.update_window(main, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    assert!(is_front(cx, main));

    let row = ElementId::from(SharedString::from(format!("table:public.{}", scratch.name)));
    step(cx, main, |window, cx| window.click(row, cx));
    assert!(is_front(cx, second.window));
    assert_eq!(strips(cx, main), ["Query 1*!"], "no second tab for it");
    assert_eq!(
        strips(cx, second.window),
        [format!("{}*! Query 2", scratch.name)]
    );
}

#[gpui_kit::test]
fn a_disconnect_and_a_delete_reach_every_window(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = notes("p3c_disc");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let main = fixture.window;
    let table = format!("public.{}", scratch.name);
    edit_first_note(cx, main, "pending");
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    menu(cx, main, tab_id(&table), "Move to new window");
    let second = popped_one(cx, &fixture);

    // The edits are in window 2, and the main window disconnects.
    step(cx, main, |window, cx| window.click("disconnect", cx));
    step(cx, main, |window, cx| {
        assert_eq!(
            label(window, "discard-dialog"),
            "Discard 1 change on local-dev?"
        );
        window.click("discard-cancel", cx);
    });
    assert_eq!(strips(cx, second.window), [format!("{}*!", scratch.name)]);
    step(cx, main, |window, cx| window.click("disconnect", cx));
    step(cx, main, |window, cx| window.click("discard-confirm", cx));
    for window in [main, second.window] {
        assert!(strips(cx, window).is_empty());
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find("connect").is_some())
        })
        .unwrap();
    }

    // Connecting in one window opens the tabs of both, each where it was.
    step(cx, second.window, |window, cx| window.click("connect", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 1")).is_some()
    });
    assert_eq!(strips(cx, main), ["Query 1*!"]);
    assert_eq!(strips(cx, second.window), [format!("{}*!", scratch.name)]);

    menu(cx, main, "rail:c-local-dev", "Delete");
    step(cx, main, |window, cx| window.click("discard-confirm", cx));
    for window in [main, second.window] {
        assert!(strips(cx, window).is_empty());
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find("rail:c-local-dev").is_none())
        })
        .unwrap();
    }
    let left = |folder: &str| {
        dir.path()
            .join(folder)
            .join("workspace")
            .join("c-local-dev.json")
            .exists()
    };
    assert!(!left("") && !left("windows/2"));
}

#[gpui_kit::test]
fn saving_a_connections_settings_asks_before_it_reconnects(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = notes("p3c_save");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let main = fixture.window;
    let table = format!("public.{}", scratch.name);
    edit_first_note(cx, main, "pending");
    menu(cx, main, tab_id(&table), "Move to new window");
    let second = popped_one(cx, &fixture);

    let save = |cx: &mut TestAppContext| {
        step(cx, main, |window, cx| window.click("edit-connection", cx));
        step(cx, main, |window, cx| {
            window.within("dialog").click("save", cx)
        });
    };
    save(cx);
    step(cx, main, |window, cx| {
        assert_eq!(
            label(window, "discard-dialog"),
            "Discard 1 change on local-dev?"
        );
        window.click("discard-cancel", cx);
    });
    cx.update_window(second.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(cell(window, 0, 2).as_deref(), Some("pending"));
    })
    .unwrap();

    save(cx);
    step(cx, main, |window, cx| window.click("discard-confirm", cx));
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        cell(window, 0, 2).as_deref() == Some("one")
    });
}

#[gpui_kit::test]
fn one_window_asks_about_an_unknown_host_key(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let main = fixture.window;
    menu(cx, main, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let tunnel = SshTunnel {
        host: "127.0.0.1".into(),
        port: 12222,
        user: "krust".into(),
        auth: SshAuth::Password,
    };
    let config = SqlConfig {
        host: "pg_private".into(),
        port: 5432,
        ssh: Some(tunnel),
        ..common::dev_postgres()
    };
    common::save_connection(
        cx,
        &fixture,
        "c-tunnel",
        "tunnel",
        ConnectionConfig::Postgres(config),
    );
    step(cx, second.window, |window, cx| {
        window.click("rail:c-tunnel", cx)
    });
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        window.try_find("host-key-dialog").is_some()
    });
    cx.update_window(main, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("host-key-dialog").is_none());
    })
    .unwrap();
}

/// Starts krust again on the config folder `dir`, with every window that was
/// open.
fn start_again(cx: &mut TestAppContext, before: Fixture, dir: &Path) -> Fixture {
    drop(before);
    cx.run_until_parked();
    let fixture = common::open(cx, dir);
    common::keep_password(cx, &fixture, &ConnectionId::new("c-local-dev"));
    cx.update(|cx| app::shell::windows::open_saved(&fixture.state, cx));
    cx.run_until_parked();
    fixture
}

#[gpui_kit::test]
fn every_window_comes_back_with_its_own_tabs(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 3);
    let main = fixture.window;
    menu(cx, main, tab_id("Query 3"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let editor = editor_of(cx, &second.shell);
    type_into_editor(cx, second.window, &editor, "SELECT 'draft'");
    step(cx, second.window, |window, cx| window.press("ctrl-n", cx));
    step(cx, second.window, |window, cx| window.press("ctrl-\\", cx));
    assert_eq!(strips(cx, second.window), ["Query 3*", "Query 4*!"]);

    // Closing the main window closes krust, without a word: nothing waits
    // for Review.
    assert!(close(cx, main));
    assert!(!is_open(cx, second.window));

    let fixture = start_again(cx, fixture, dir.path());
    let main = fixture.window;
    let second = popped_one(cx, &fixture);
    assert!(is_front(cx, main));
    assert!(strips(cx, second.window).is_empty(), "not connected yet");
    step(cx, main, |window, cx| window.click("rail:c-local-dev", cx));
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 4")).is_some()
    });
    assert_eq!(strips(cx, main), ["Query 1 Query 2*!"]);
    assert_eq!(strips(cx, second.window), ["Query 3*", "Query 4*!"]);
    step(cx, second.window, |window, cx| {
        window.click(tab_id("Query 3"), cx)
    });
    assert_eq!(sql_of(cx, &second.shell), "SELECT 'draft'");
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(strips(cx, main), ["Query 1 Query 2 Query 5*!"]);

    // Once the user closes it, window 2 stays closed.
    assert!(close(cx, second.window));
    assert!(is_open(cx, main), "closing window 2 leaves krust open");
    assert_eq!(strips(cx, main), ["Query 1 Query 2 Query 5*!"]);
    assert!(close(cx, main));
    let fixture = start_again(cx, fixture, dir.path());
    popped(cx, &fixture, 0);
}

#[gpui_kit::test]
fn sql_that_waits_for_its_connection_outlives_its_window(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    menu(cx, fixture.window, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let editor = editor_of(cx, &second.shell);
    type_into_editor(cx, second.window, &editor, "SELECT 'unseen'");
    // krust dies once the typing is saved.
    cx.executor().advance_clock(Duration::from_millis(1100));
    cx.run_until_parked();
    for window in [second.window, fixture.window] {
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
    drop(second);

    // Window 2 closes before its connection opened. Nothing on screen said
    // that it held a query.
    let fixture = start_again(cx, fixture, dir.path());
    let second = popped_one(cx, &fixture);
    assert!(close(cx, second.window));
    let main = fixture.window;
    step(cx, main, |window, cx| window.click("rail:c-local-dev", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 2")).is_some()
    });
    step(cx, main, |window, cx| window.click(tab_id("Query 2"), cx));
    assert_eq!(sql_of(cx, &fixture.shell), "SELECT 'unseen'");
}

#[gpui_kit::test]
fn tabs_that_still_wait_join_the_main_window_unseen(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let main = fixture.window;
    common::save_connection(cx, &fixture, "c-maria", "maria", Store::MariaDb.config());
    step(cx, main, |window, cx| window.click("rail:c-maria", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find("new-query").is_some()
    });
    // Up to a number that no query of local-dev has.
    for number in 1..=3 {
        step(cx, main, |window, cx| window.click("rail:c-maria", cx));
        step(cx, main, |window, cx| window.press("ctrl-n", cx));
        if number < 3 {
            step(cx, main, |window, cx| window.press("ctrl-w", cx));
        }
    }
    menu(cx, main, tab_id("Query 3"), "Move to new window");
    popped_one(cx, &fixture);
    assert!(close(cx, main));

    let fixture = start_again(cx, fixture, dir.path());
    let main = fixture.window;
    let second = popped_one(cx, &fixture);
    step(cx, main, |window, cx| window.click("rail:c-local-dev", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 1")).is_some()
    });
    step(cx, main, |window, cx| window.click(tab_id("Query 1"), cx));
    assert!(close(cx, second.window));
    assert_eq!(strips(cx, main), ["Query 1*! Query 2"]);
    type_keys(cx, main, "SELECT 1");
    assert_eq!(sql_of(cx, &fixture.shell), "SELECT 1");
}

/// krust can end while a tab moves, after the new window saved it and before
/// the old one did. An older krust can also have run in between.
#[gpui_kit::test]
fn two_windows_that_saved_the_same_tabs_lose_no_sql(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 1);
    cx.update_window(fixture.window, |_, window, _| window.remove_window())
        .unwrap();
    let id = ConnectionId::new("c-local-dev");
    let query = |number: u32, sql: &str| SavedTab::Query {
        number,
        sql: sql.into(),
    };
    let table = SavedTab::Table {
        schema: "public".into(),
        name: "type_matrix".into(),
    };
    for (window, tabs) in [
        (1, vec![table.clone(), query(1, "SELECT 'main'")]),
        (
            2,
            vec![query(1, "SELECT 'other'"), table, query(2, "SELECT 2")],
        ),
    ] {
        let saved = Workspace {
            tabs,
            active: Some(0),
        };
        saved.save(&window_dir(dir.path(), window), &id).unwrap();
    }

    let fixture = start_again(cx, fixture, dir.path());
    let main = fixture.window;
    let second = popped_one(cx, &fixture);
    step(cx, main, |window, cx| window.click("rail:c-local-dev", cx));
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 2")).is_some()
    });
    // The layout of the main window knew Query 1 and not the table.
    assert_eq!(strips(cx, main), ["Query 1 type_matrix*!"]);
    assert_eq!(strips(cx, second.window), ["Query 3*! Query 2"]);
    assert_eq!(sql_of(cx, &second.shell), "SELECT 'other'");
    step(cx, main, |window, cx| window.click(tab_id("Query 1"), cx));
    assert_eq!(sql_of(cx, &fixture.shell), "SELECT 'main'");
}

#[gpui_kit::test]
fn a_modal_question_keeps_the_tab_where_it_is(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let main = fixture.window;
    // The dialog opens in the middle of a drag, as when a connection fails.
    let at = drag(cx, main, "Query 1", |window| {
        point(window.viewport_size().width + px(80.), px(300.))
    });
    cx.update_window(main, |_, window, cx| {
        fixture
            .shell
            .update(cx, |shell, cx| shell.open_settings(window, cx));
        window.pointer_up(at, MouseButton::Left, cx);
    })
    .unwrap();
    popped(cx, &fixture, 0);
}

/// Every file below `dir` with its content.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    found
}

#[gpui_kit::test]
fn an_unreadable_connections_file_costs_no_tabs(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    menu(cx, fixture.window, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let editor = editor_of(cx, &second.shell);
    type_into_editor(cx, second.window, &editor, "SELECT 'kept'");
    assert!(close(cx, fixture.window));

    let connections = dir.path().join("connections.json");
    let good = fs::read(&connections).unwrap();
    fs::write(&connections, "{ not json").unwrap();
    let before = files(dir.path());
    drop(fixture);
    cx.run_until_parked();
    let fixture = common::open(cx, dir.path());
    cx.update(|cx| app::shell::windows::open_saved(&fixture.state, cx));
    // Window 2 has nothing to show, so there is no blank one to close.
    popped(cx, &fixture, 0);
    assert!(close(cx, fixture.window));
    assert_eq!(files(dir.path()), before);

    fs::write(&connections, good).unwrap();
    let fixture = start_again(cx, fixture, dir.path());
    let second = popped_one(cx, &fixture);
    step(cx, fixture.window, |window, cx| {
        window.click("rail:c-local-dev", cx)
    });
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 2")).is_some()
    });
    assert_eq!(sql_of(cx, &second.shell), "SELECT 'kept'");
    assert_eq!(strips(cx, fixture.window), ["Query 1*!"]);
}

/// Makes every save below `folder` fail, for root too: a file is in its way.
fn block(folder: &Path) {
    if folder.exists() {
        fs::rename(folder, folder.with_extension("before")).unwrap();
    }
    fs::write(folder, "").unwrap();
}

fn unblock(folder: &Path) {
    fs::remove_file(folder).unwrap();
    let before = folder.with_extension("before");
    if before.exists() {
        fs::rename(before, folder).unwrap();
    }
}

fn saved_sql(config: &Path, window: u32) -> Vec<String> {
    let id = ConnectionId::new("c-local-dev");
    let tabs = Workspace::load(&window_dir(config, window), &id).tabs;
    tabs.into_iter()
        .filter_map(|tab| match tab {
            SavedTab::Query { sql, .. } => Some(sql),
            _ => None,
        })
        .collect()
}

#[gpui_kit::test]
fn a_moved_tab_stays_in_the_old_file_until_the_new_one_is_written(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path();
    let fixture = open_queries(cx, config, 2);
    let main = fixture.window;
    let editor = editor_of(cx, &fixture.shell);
    type_into_editor(cx, main, &editor, "SELECT 'moved'");

    // Window 2 cannot save. The main window's file keeps the tab, also when
    // it saves for another reason.
    block(&config.join("windows"));
    menu(cx, main, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    assert_eq!(strips(cx, main), ["Query 1*!"]);
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(saved_sql(config, 1), ["", "", "SELECT 'moved'"]);

    // Once window 2 saves, the tab is in its file only.
    unblock(&config.join("windows"));
    type_into_editor(cx, second.window, &editor, " AS v");
    cx.executor().advance_clock(Duration::from_millis(1100));
    cx.run_until_parked();
    assert_eq!(saved_sql(config, 2), ["SELECT 'moved' AS v"]);
    assert_eq!(saved_sql(config, 1), ["", ""]);

    // The same on the way back: window 2 is gone, and its file is not.
    block(&config.join("workspace"));
    cx.update_window(second.window, |_, window, cx| {
        window.click("back-to-main", cx)
    })
    .unwrap();
    cx.run_until_parked();
    popped(cx, &fixture, 0);
    assert_eq!(strips(cx, main), ["Query 1 Query 3 Query 2*!"]);
    assert_eq!(saved_sql(config, 2), ["SELECT 'moved' AS v"]);

    unblock(&config.join("workspace"));
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(saved_sql(config, 1), ["", "", "SELECT 'moved' AS v", ""]);
    assert!(!window_dir(config, 2).exists());
}

#[gpui_kit::test]
fn waiting_sql_outlives_its_window_when_the_main_one_cannot_save(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path();
    let fixture = open_queries(cx, config, 2);
    menu(cx, fixture.window, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let editor = editor_of(cx, &second.shell);
    type_into_editor(cx, second.window, &editor, "SELECT 'waits'");
    assert!(close(cx, fixture.window));

    let fixture = start_again(cx, fixture, config);
    let second = popped_one(cx, &fixture);
    block(&config.join("workspace"));
    assert!(close(cx, second.window));
    assert_eq!(saved_sql(config, 2), ["SELECT 'waits'"]);

    // Closing krust tries again, although the tab never opened.
    unblock(&config.join("workspace"));
    assert!(close(cx, fixture.window));
    assert_eq!(saved_sql(config, 1), ["", "SELECT 'waits'"]);
    assert!(!window_dir(config, 2).exists());
}

#[gpui_kit::test]
fn every_tab_of_a_closed_window_reopens(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 3);
    let main = fixture.window;
    step(cx, main, |window, cx| window.click("tab-close:Query 1", cx));
    menu(cx, main, tab_id("Query 3"), "Move to new window");
    let second = popped_one(cx, &fixture);
    for number in 3..=27 {
        if number > 3 {
            step(cx, second.window, |window, cx| window.press("ctrl-n", cx));
        }
        let editor = editor_of(cx, &second.shell);
        set_editor_sql(cx, second.window, &editor, &format!("SELECT {number}"));
    }
    assert!(close(cx, second.window));

    // A reconnect in between takes none of them away.
    step(cx, main, |window, cx| window.click("disconnect", cx));
    step(cx, main, |window, cx| window.click("connect", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 2")).is_some()
    });
    for number in (3..=27).rev() {
        step(cx, main, |window, cx| window.press("ctrl-shift-t", cx));
        assert_eq!(sql_of(cx, &fixture.shell), format!("SELECT {number}"));
    }
    // Then what was closed before the window.
    step(cx, main, |window, cx| window.press("ctrl-shift-t", cx));
    assert!(strips(cx, main)[0].ends_with("Query 1*!"));
}

/// Window 2 with a query of local-dev, then one of maria, in two panes or on
/// one strip. The query of local-dev has the focus.
fn window_on_two_connections(
    cx: &mut TestAppContext,
    dir: &Path,
    split: bool,
) -> (Fixture, Popped) {
    let fixture = open_queries(cx, dir, 1);
    let main = fixture.window;
    common::save_connection(cx, &fixture, "c-maria", "maria", Store::MariaDb.config());
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    menu(cx, main, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    let window = second.window;
    step(cx, window, |window, cx| window.click("rail:c-maria", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("new-query").is_some()
    });
    step(cx, window, |window, cx| window.press("ctrl-n", cx));
    if split {
        step(cx, window, |window, cx| window.press("ctrl-\\", cx));
    }
    step(cx, window, |window, cx| window.click(tab_id("Query 2"), cx));
    let both = if split {
        vec!["Query 2*!", "Query 1*"]
    } else {
        vec!["Query 2*! Query 1"]
    };
    assert_eq!(strips(cx, window), both);
    (fixture, second)
}

fn type_keys(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    step(cx, window, |window, cx| window.input(text, cx));
}

#[gpui_kit::test]
fn a_reconnect_elsewhere_leaves_the_keyboard_where_the_user_types(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    for (split, clicks) in [(true, true), (true, false), (false, true), (false, false)] {
        let dir = tempfile::tempdir().unwrap();
        let (fixture, second) = window_on_two_connections(cx, dir.path(), split);
        let (main, window) = (fixture.window, second.window);
        step(cx, main, |window, cx| window.click("disconnect", cx));
        assert_eq!(strips(cx, window), ["Query 1*!"]);
        // Without a click, the tab left on screen has the keyboard.
        if clicks {
            click_below(cx, window, "Query 1");
        }
        type_keys(cx, window, "SELECT 1");

        step(cx, main, |window, cx| window.click("connect", cx));
        settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find(tab_id("Query 2")).is_some()
        });
        let both = if split {
            vec!["Query 2*", "Query 1*!"]
        } else {
            vec!["Query 2 Query 1*!"]
        };
        assert_eq!(strips(cx, window), both, "{split} {clicks}");
        type_keys(cx, window, " + 1");
        assert_eq!(sql_of(cx, &second.shell), "SELECT 1 + 1");
        step(cx, window, |window, cx| window.press("ctrl-w", cx));
        assert_eq!(strips(cx, window), ["Query 2*!"], "Ctrl W closed Query 1");
        for window in [window, main] {
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
        }
    }
}

#[gpui_kit::test]
fn shortcuts_work_on_after_another_window_took_the_tab_away(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = notes("p3c_keys");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let main = fixture.window;
    let table = format!("public.{}", scratch.name);
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    menu(cx, main, tab_id(&table), "Move to new window");
    let second = popped_one(cx, &fixture);
    step(cx, second.window, |window, cx| window.press("ctrl-n", cx));
    step(cx, second.window, |window, cx| {
        window.click(tab_id(&table), cx)
    });
    let quick_open = |cx: &mut TestAppContext| {
        assert!(is_front(cx, second.window));
        step(cx, second.window, |window, cx| window.press("ctrl-p", cx));
        cx.update_window(second.window, |_, window, _| {
            assert!(window.try_find("quick-open-input").is_some());
        })
        .unwrap();
        step(cx, second.window, |window, cx| window.press("escape", cx));
    };
    quick_open(cx);

    // The main window deletes the table that window 2 shows.
    let row = ElementId::from(SharedString::from(format!("table:{table}")));
    menu(cx, main, row, "Delete table");
    step(cx, main, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id(&table)).is_none()
    });
    assert_eq!(strips(cx, second.window), ["Query 2*!"]);
    type_keys(cx, second.window, "SELECT 2");
    assert_eq!(sql_of(cx, &second.shell), "SELECT 2");

    // Then it disconnects, with the keyboard in a tab and in the sidebar.
    for in_sidebar in [false, true] {
        if in_sidebar {
            step(cx, main, |window, cx| window.click("connect", cx));
            settle(cx, second.window, LIVE_WAIT, |window, _| {
                window.try_find("tree-filter").is_some()
            });
            step(cx, second.window, |window, cx| {
                window.click("tree-filter", cx)
            });
        }
        step(cx, main, |window, cx| window.click("disconnect", cx));
        assert!(strips(cx, second.window).is_empty());
        quick_open(cx);
    }
}

#[gpui_kit::test]
fn a_dialog_keeps_the_keyboard_when_tabs_arrive_behind_it(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let main = fixture.window;
    let open_dialog = |cx: &mut TestAppContext| {
        step(cx, main, |window, cx| {
            window.activate_window();
            fixture
                .shell
                .update(cx, |shell, cx| shell.open_dialog(None, window, cx));
        });
        step(cx, main, |window, cx| {
            window.within("dialog").click("field-name", cx)
        });
    };
    let name = |cx: &mut TestAppContext| {
        cx.update_window(main, |_, window, cx| {
            window.render_frame(cx);
            let name = window.within("dialog").find("field-name");
            name.value().unwrap_or_default().to_owned()
        })
        .unwrap()
    };
    menu(cx, main, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    click_below(cx, main, "Query 1");
    open_dialog(cx);
    cx.update_window(second.window, |_, window, cx| {
        window.click("back-to-main", cx)
    })
    .unwrap();
    cx.run_until_parked();
    popped(cx, &fixture, 0);
    type_keys(cx, main, "shop");
    assert_eq!(name(cx), "shop");
    // The tab on screen gets the keyboard back from the dialog.
    step(cx, main, |window, cx| window.press("escape", cx));
    assert_eq!(strips(cx, main), ["Query 1*! Query 2"]);
    type_keys(cx, main, "SELECT 1");
    assert_eq!(sql_of(cx, &fixture.shell), "SELECT 1");

    // A connect in another window opens tabs here behind a dialog too.
    menu(cx, main, tab_id("Query 2"), "Move to new window");
    let second = popped_one(cx, &fixture);
    step(cx, second.window, |window, cx| {
        window.click("disconnect", cx)
    });
    open_dialog(cx);
    step(cx, second.window, |window, cx| window.click("connect", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 1")).is_some()
    });
    type_keys(cx, main, "cache");
    assert_eq!(name(cx), "cache");
}

#[gpui_kit::test]
fn delete_in_the_connection_dialog_asks_for_the_edits_of_every_window(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = notes("p3c_del");
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let main = fixture.window;
    let table = format!("public.{}", scratch.name);
    edit_first_note(cx, main, "pending");
    menu(cx, main, tab_id(&table), "Move to new window");
    let second = popped_one(cx, &fixture);

    step(cx, main, |window, cx| window.click("edit-connection", cx));
    step(cx, main, |window, cx| {
        window.within("dialog").click("delete", cx)
    });
    let confirm = |cx: &mut TestAppContext| {
        step(cx, main, |window, cx| {
            window.within("dialog").click("delete-confirm", cx)
        });
        cx.update_window(main, |_, window, _| {
            assert_eq!(
                label(window, "discard-dialog"),
                "Discard 1 change on local-dev?"
            );
        })
        .unwrap();
    };
    confirm(cx);
    step(cx, main, |window, cx| window.click("discard-cancel", cx));
    cx.update_window(second.window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(cell(window, 0, 2).as_deref(), Some("pending"));
    })
    .unwrap();

    // Cancel went back to the connection dialog.
    confirm(cx);
    step(cx, main, |window, cx| window.click("discard-confirm", cx));
    assert!(strips(cx, second.window).is_empty());
    for window in [main, second.window] {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("rail:c-local-dev").is_none());
            assert!(window.try_find("dialog").is_none());
        })
        .unwrap();
    }
}

struct TwoRedisWindows {
    main: AnyWindowHandle,
    /// Has the console.
    second: AnyWindowHandle,
    driver: Arc<RedisDriver>,
    /// A key in DB 0 and one in DB 1, with names of the same length.
    keys: [RedisKey; 2],
    _fixture: Fixture,
    _guard: RedisKeyGuard,
}

/// The main window lists the keys of this test. Window 2 has the console.
fn two_redis_windows(cx: &mut TestAppContext, dir: &Path) -> TwoRedisWindows {
    let prefix = unique_prefix("p3c_db").replace(':', "_");
    let mut guard = RedisKeyGuard::new();
    let keys = [0, 1].map(|db| {
        let key = guard.track(db, format!("{prefix}in{db}"));
        guard.track(db, format!("{prefix}new"));
        let (driver, scratch) = (dev_redis_driver(db.into()), key.clone());
        common::block(async move { driver.set_string(&scratch, "x", false).await.unwrap() });
        key
    });
    let (fixture, main) = open_redis_connection(cx, dir, false);
    step(cx, main, |window, cx| {
        window.click("redis-pattern", cx);
        window.input(&format!("{prefix}*"), cx);
        window.press("enter", cx);
    });
    step(cx, main, |window, cx| window.click("redis-console", cx));
    menu(cx, main, tab_id("Console"), "Move to new window");
    let second = popped_one(cx, &fixture).window;
    let id = ConnectionId::new("c-local-redis");
    let driver = cx.read(|cx| fixture.state.sessions.read(cx).redis(&id).unwrap());
    TwoRedisWindows {
        main,
        second,
        driver,
        keys,
        _fixture: fixture,
        _guard: guard,
    }
}

fn key_row(key: &RedisKey) -> ElementId {
    ElementId::from(SharedString::from(format!("redis-key:{key}")))
}

fn wait_for_keys(cx: &mut TestAppContext, window: AnyWindowHandle, listed: &[&RedisKey]) {
    settle(cx, window, LIVE_WAIT, |window, _| {
        listed
            .iter()
            .all(|key| window.try_find(key_row(key)).is_some())
    });
}

fn database(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        label(window, "redis-db-select")
    })
    .unwrap()
}

fn run_in_console(cx: &mut TestAppContext, window: AnyWindowHandle, command: &str, reply: &str) {
    step(cx, window, |window, cx| {
        window.click("redis-console-input", cx);
        window.input(command, cx);
        window.press("enter", cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-console-output").ends_with(&format!("> {command}\n{reply}"))
    });
}

fn pick_database(cx: &mut TestAppContext, window: AnyWindowHandle, database: u16) {
    step(cx, window, |window, cx| window.click("redis-db-select", cx));
    let row = ElementId::from(SharedString::from(format!("redis-db:{database}")));
    step(cx, window, |window, cx| window.click(row, cx));
}

#[gpui_kit::test]
fn every_window_follows_the_redis_database(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let redis = two_redis_windows(cx, dir.path());
    let (main, second) = (redis.main, redis.second);
    let [in0, in1] = &redis.keys;
    wait_for_keys(cx, main, &[in0]);
    step(cx, main, |window, cx| window.click(key_row(in0), cx));
    assert_eq!(strips(cx, main), [format!("{in0}*!")]);

    // The console of window 2 switches. The main window lists that database
    // and closes the key of the old one, as it does for its own switch.
    run_in_console(cx, second, "SELECT 1", "OK");
    wait_for_keys(cx, main, &[in1]);
    assert_eq!(database(cx, main), "DB 1");
    assert_eq!(database(cx, second), "DB 1");
    assert!(strips(cx, main).is_empty());
    step(cx, main, |window, cx| window.click("redis-new-key", cx));
    let created = RedisKey::from(in1.to_string().replace("in1", "new"));
    step(cx, main, |window, cx| {
        let mut dialog = window.within("dialog");
        dialog.click("redis-new-key-name", cx);
        dialog.input(created.as_text().unwrap(), cx);
        dialog.click("redis-new-key-create", cx);
    });
    let tab = tab_id(&format!("db1:{created}"));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab.clone()).is_some()
    });

    // The picker of the main window switches the console along.
    pick_database(cx, main, 0);
    wait_for_keys(cx, main, &[in0]);
    assert_eq!(database(cx, second), "DB 0");
    run_in_console(cx, second, &format!("EXISTS {in0} {in1}"), "(integer) 1");

    // No window shows a database that it is not on.
    pick_database(cx, main, 1);
    wait_for_keys(cx, main, &[in1, &created]);
    run_in_console(cx, second, &format!("DEL {created}"), "(integer) 1");
}

#[gpui_kit::test]
fn a_new_key_goes_to_the_database_that_the_dialog_opened_on(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let redis = two_redis_windows(cx, dir.path());
    let (main, second) = (redis.main, redis.second);
    let created = redis.keys[0].to_string().replace("in0", "new");
    step(cx, main, |window, cx| window.click("redis-new-key", cx));
    step(cx, main, |window, cx| {
        let mut dialog = window.within("dialog");
        dialog.click("redis-new-key-name", cx);
        dialog.input(&created, cx);
    });
    run_in_console(cx, second, "SELECT 1", "OK");
    step(cx, main, |window, cx| {
        window.within("dialog").click("redis-new-key-create", cx)
    });
    settle(cx, main, LIVE_WAIT, |window, _| {
        label(window, "redis-new-key-error").contains("active database changed to DB 1")
    });
    run_in_console(cx, second, &format!("EXISTS {created}"), "(integer) 0");
}

#[gpui_kit::test]
fn the_key_list_never_shows_another_database_under_its_label(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let redis = two_redis_windows(cx, dir.path());
    let main = redis.main;
    let [in0, in1] = &redis.keys;
    wait_for_keys(cx, main, &[in0]);
    // A switch that no window heard of, as when the window that asked closed.
    let driver = redis.driver.clone();
    common::block(async move { driver.select_db(1).await.unwrap() });
    step(cx, main, |window, cx| window.click("redis-reload-keys", cx));
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(key_row(in0)).is_none()
    });
    thread::sleep(Duration::from_millis(300));
    step(cx, main, |window, _| {
        assert!(window.try_find(key_row(in1)).is_none());
    });
    assert_eq!(database(cx, main), "DB 0");
    // Picking the shown database again puts the connection right.
    pick_database(cx, main, 0);
    wait_for_keys(cx, main, &[in0]);
}

/// A Structure tab moves with its drafts while a popover is open. The popover
/// stays behind, and the foreign key search follows the new window's tree.
#[gpui_kit::test]
fn a_structure_tab_moves_with_its_drafts_and_goes_on(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let store = Store::Postgres;
    let zones = Scratch::create("f14_mzone", "id int PRIMARY KEY", "SELECT 1");
    let table = notes("f14_move");
    let dir = tempfile::tempdir().unwrap();
    let fixture = structure::open_structure(cx, dir.path(), store, &table.name, false);
    let main = fixture.window;
    // A query tab stays, so the main window goes on.
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    let tab = tab_id(&format!("public.{}", table.name));
    step(cx, main, |window, cx| window.click(tab.clone(), cx));
    structure::edit(cx, main, 1, structure::TYPE, "varchar(80)");
    structure::open_cell(cx, main, 0, structure::FOREIGN_KEY);
    step(cx, main, |window, cx| window.press("ctrl-p", cx));
    step(cx, main, |window, cx| {
        window.input("Move to new window", cx)
    });
    step(cx, main, |window, cx| window.press("enter", cx));

    let second = popped_one(cx, &fixture);
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        label(window, "structure-pending") == "1 change"
    });
    cx.update_window(second.window, |_, window, _| {
        assert!(window.try_find("structure-popover").is_none());
    })
    .unwrap();
    structure::draft_key(cx, second.window, store, "id", &zones.name, "id");
    step(cx, second.window, |window, cx| window.press("escape", cx));
    step(cx, second.window, |window, cx| {
        assert_eq!(label(window, "structure-pending"), "2 changes");
        window.click("structure-review-open", cx)
    });
    zones.run("INSERT INTO {table} VALUES (1), (2)");
    structure::apply_review(cx, second.window);
    settle(cx, second.window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
    let details = structure::describe(store, &table.name);
    assert_eq!(details.foreign_keys.len(), 1);
    assert_eq!(details.columns[1].column.db_type, "character varying(80)");
}
