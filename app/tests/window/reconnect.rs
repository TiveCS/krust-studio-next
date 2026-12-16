//! F10: a SQL editor tab whose connection the server drops keeps working,
//! with its tab, its SQL and a notice that the session was reset.

use std::{thread, time::Duration};

use app::sql_editor::{RECONNECTED_NOTICE, results::result_cell_id};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, test::TestWindowExt as _,
};
use krust_core::model::{ConnectionConfig, SqlConfig};

use crate::{
    common::{self, LIVE_WAIT, Store, label, live, settle},
    sql_editor::{open_connected_query_tab, open_query_tab_with_config, set_editor_sql},
};
use app::sql_editor::SqlEditor;

fn session_id_sql(store: Store) -> &'static str {
    match store {
        Store::Postgres => "SELECT pg_backend_pid()",
        Store::MariaDb => "SELECT CONNECTION_ID()",
    }
}

fn kill_sql(store: Store, id: &str) -> String {
    match store {
        Store::Postgres => format!("SELECT pg_terminate_backend({id})"),
        Store::MariaDb => format!("KILL CONNECTION {id}"),
    }
}

/// Runs the editor's SQL with Run and waits until the status and the first
/// result cell settle.
fn run(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("sql-run", cx);
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        let status = label(window, "sql-status");
        status != "Running…" && status != "Reconnecting…"
    });
}

fn first_cell(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, _| label(window, result_cell_id(0, 0)))
        .unwrap()
}

fn status(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        label(window, "sql-status")
    })
    .unwrap()
}

fn active_editor(cx: &mut TestAppContext, fixture: &common::Fixture) -> Entity<SqlEditor> {
    cx.read(|cx| fixture.shell.read(cx).active_sql_editor())
        .expect("the query tab stays open")
}

fn a_dropped_editor_session_reconnects_and_keeps_the_tab(cx: &mut TestAppContext, store: Store) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), store);
    let window = fixture.window;
    let killer = store.driver();

    set_editor_sql(cx, window, &sql_editor, session_id_sql(store));
    run(cx, window);
    let old = first_cell(cx, window);
    assert!(!old.is_empty(), "{store:?}: the session id shows");

    let kill = kill_sql(store, &old);
    common::block(async move { killer.execute(&kill).await }).unwrap();
    thread::sleep(Duration::from_millis(300));

    run(cx, window);
    let new = first_cell(cx, window);
    assert!(
        !new.is_empty() && new != old,
        "{store:?}: ran on a new session"
    );
    assert_eq!(status(cx, window), RECONNECTED_NOTICE, "{store:?}");
    assert_eq!(
        active_editor(cx, &fixture).entity_id(),
        sql_editor.entity_id(),
        "{store:?}: the same tab is still open"
    );
    let sql = cx.read(|cx| sql_editor.read(cx).editor().read(cx).text().to_string());
    assert_eq!(sql, session_id_sql(store), "{store:?}: the SQL is kept");
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("sql-reconnect").is_none());
    })
    .unwrap();

    // The notice stays until the next run, which runs on the same new
    // session.
    run(cx, window);
    assert_eq!(first_cell(cx, window), new);
    assert_eq!(status(cx, window), "Ready", "{store:?}");
}

#[gpui_kit::test]
fn postgres_dropped_editor_session_reconnects_and_keeps_the_tab(cx: &mut TestAppContext) {
    a_dropped_editor_session_reconnects_and_keeps_the_tab(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_dropped_editor_session_reconnects_and_keeps_the_tab(cx: &mut TestAppContext) {
    a_dropped_editor_session_reconnects_and_keeps_the_tab(cx, Store::MariaDb);
}

/// A Postgres login role that a test creates and drops when it ends.
struct ScratchRole {
    name: String,
    admin: std::sync::Arc<dyn krust_core::sql::SqlDriver>,
}

impl ScratchRole {
    const PASSWORD: &str = "f10-dev";

    fn create() -> Self {
        // One role per test: tests in this binary run at once, and each one
        // ends every session of its role.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let role = Self {
            name: format!("f10_role_{}_{n}", std::process::id()),
            admin: Store::Postgres.driver(),
        };
        role.run(&format!("DROP ROLE IF EXISTS {}", role.name));
        role.run(&format!(
            "CREATE ROLE {} LOGIN PASSWORD '{}'",
            role.name,
            Self::PASSWORD
        ));
        role
    }

    fn run(&self, sql: &str) {
        let admin = self.admin.clone();
        let sql = sql.to_owned();
        common::block(async move { admin.execute(&sql).await })
            .unwrap_or_else(|error| panic!("scratch role statement failed: {error}"));
    }

    fn config(&self) -> ConnectionConfig {
        ConnectionConfig::Postgres(SqlConfig {
            user: self.name.clone(),
            ..common::dev_postgres()
        })
    }

    /// Ends every session of the role.
    fn drop_sessions(&self) {
        self.run(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{}'",
            self.name
        ));
        thread::sleep(Duration::from_millis(300));
    }

    fn set_login(&self, login: bool) {
        let keyword = if login { "LOGIN" } else { "NOLOGIN" };
        self.run(&format!("ALTER ROLE {} {keyword}", self.name));
    }
}

impl Drop for ScratchRole {
    fn drop(&mut self) {
        let admin = self.admin.clone();
        let name = self.name.clone();
        let result = common::block(async move {
            admin
                .execute(&format!(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{name}'"
                ))
                .await?;
            admin.execute(&format!("DROP ROLE IF EXISTS {name}")).await
        });
        if let Err(error) = result {
            eprintln!("could not drop scratch role {}: {error}", self.name);
        }
    }
}

#[gpui_kit::test]
fn postgres_reconnect_button_appears_when_reconnecting_fails(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let role = ScratchRole::create();
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) =
        open_query_tab_with_config(cx, dir.path(), role.config(), ScratchRole::PASSWORD);
    let window = fixture.window;
    set_editor_sql(cx, window, &sql_editor, "SELECT 41 + 1");
    run(cx, window);
    assert_eq!(first_cell(cx, window), "42");

    // The server drops the session and refuses new ones.
    role.set_login(false);
    role.drop_sessions();
    run(cx, window);
    assert_eq!(status(cx, window), "Connection lost");
    cx.update_window(window, |_, window, _| {
        let error = label(window, "sql-error");
        assert!(error.contains("Reconnecting failed"), "{error}");
        assert!(window.try_find("sql-reconnect").is_some());
    })
    .unwrap();

    // Reconnect fails while the server still refuses.
    cx.update_window(window, |_, window, cx| window.click("sql-reconnect", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status").starts_with("Reconnect failed")
    });

    role.set_login(true);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("sql-reconnect", cx)
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == RECONNECTED_NOTICE
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sql-reconnect").is_none());
    })
    .unwrap();

    run(cx, window);
    assert_eq!(first_cell(cx, window), "42");
    assert_eq!(status(cx, window), "Ready");
    assert_eq!(
        active_editor(cx, &fixture).entity_id(),
        sql_editor.entity_id()
    );
}

/// A manual Reconnect reports its own result: until it does, the status
/// stays "Reconnecting…" and Run waits, even once a render can see the new
/// session's count. Otherwise a run started in that gap ends on a stale
/// "Reconnected" notice.
#[gpui_kit::test]
fn postgres_manual_reconnect_keeps_reconnecting_until_it_reports(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let role = ScratchRole::create();
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) =
        open_query_tab_with_config(cx, dir.path(), role.config(), ScratchRole::PASSWORD);
    let window = fixture.window;
    set_editor_sql(cx, window, &sql_editor, "SELECT 41 + 1");
    run(cx, window);
    assert_eq!(first_cell(cx, window), "42");

    role.set_login(false);
    role.drop_sessions();
    run(cx, window);
    assert_eq!(status(cx, window), "Connection lost");
    role.set_login(true);

    // Start the Reconnect, then let core swap in the new session without
    // running the editor's task that reports the result.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("sql-reconnect", cx)
    })
    .unwrap();
    cx.run_until_parked();
    let started = std::time::Instant::now();
    while cx.read(|cx| sql_editor.read(cx).reconnects()) == 0 {
        assert!(
            started.elapsed() < LIVE_WAIT,
            "the reconnect did not finish"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(status(cx, window), "Reconnecting…");
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find("sql-run").disabled(),
            Some(true),
            "Run waits for the Reconnect"
        );
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == RECONNECTED_NOTICE
    });
    run(cx, window);
    assert_eq!(first_cell(cx, window), "42");
    assert_eq!(status(cx, window), "Ready");
}
