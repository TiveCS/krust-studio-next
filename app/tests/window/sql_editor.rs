use std::{
    collections::BTreeSet,
    rc::Rc,
    sync::{Arc, RwLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use app::sql_editor::{
    SqlEditor,
    completion::SqlCompletionProvider,
    results::{ResultGrid, result_cell_id},
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, ElementId, Entity, ParentElement as _, Render,
    Styled as _, TestAppContext, Window, WindowOptions,
    base::input::DiagnosticSeverity,
    component::{
        Sizable as _,
        input::{Editor, EditorState, ShowCompletions, highlight_contains},
        table::{DataTable, TableDelegate as _, TableState},
        v_flex,
    },
    div, px,
    test::TestWindowExt as _,
};
use krust_core::{
    connections::{ConnectionStore, MemorySecrets, PasswordChange},
    model::{
        Cell, ColorPreset, Column, ColumnKind, Connection, ConnectionConfig, ConnectionId,
        ResultSet, Secret, SqlConfig,
    },
    sql::{
        ColumnInfo, Dialect, SqlDriver, TableKind,
        mariadb::MariaDbDriver,
        postgres::PgDriver,
        query::{CatalogTable, QueryHistory, SchemaCatalog},
    },
    ssh::KnownHosts,
};

use crate::common::{self, Fixture, LIVE_WAIT, Scratch, Store, label, live, open, settle};

struct EditorAndGridHarness {
    editor: Entity<EditorState>,
    table: Entity<TableState<ResultGrid>>,
}

impl Render for EditorAndGridHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        v_flex()
            .size_full()
            .child(div().h(px(200.)).child(Editor::new(&self.editor).h_full()))
            .child(
                div()
                    .flex_1()
                    .child(DataTable::new(&self.table).with_size(px(28.))),
            )
    }
}

#[gpui_kit::test]
fn non_live_sql_editor_completion_and_result_grid_render(cx: &mut TestAppContext) {
    cx.update(app::init);
    cx.update(|cx| cx.set_reduce_motion(true));

    let catalog = Arc::new(RwLock::new(SchemaCatalog {
        schemas: vec!["public".into()],
        tables: vec![CatalogTable {
            schema: "public".into(),
            name: "orders".into(),
            kind: TableKind::Table,
            columns: vec![ColumnInfo {
                column: Column {
                    name: "email".into(),
                    db_type: "text".into(),
                    kind: ColumnKind::Text,
                },
                nullable: true,
                default: None,
                comment: Some("buyer contact".into()),
                collation: None,
                on_update: None,
                attributes: Vec::new(),
                check: None,
                generated: false,
            }],
            keys: Vec::new(),
        }],
        focused_schema: Some("public".into()),
    }));

    let mut set = ResultSet::new(vec![
        Column {
            name: "id".into(),
            db_type: "int4".into(),
            kind: ColumnKind::Integer,
        },
        Column {
            name: "note".into(),
            db_type: "text".into(),
            kind: ColumnKind::Text,
        },
        Column {
            name: "raw".into(),
            db_type: "bytea".into(),
            kind: ColumnKind::Binary,
        },
    ]);
    set.push_row([
        Cell::Text("7".into()),
        Cell::Null,
        Cell::Bytes {
            len: 2,
            preview: vec![0xca, 0xfe],
        },
    ]);

    let opening = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            let editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language("sql")
                    .default_value("SELECT o.em FROM public.orders o");
                state.lsp_mut().completion_provider = Some(Rc::new(SqlCompletionProvider::new(
                    Dialect::Postgres,
                    catalog,
                )));
                state.lsp_mut().completion_menu.max_width = px(520.);
                state
                    .lsp_mut()
                    .set_completion_highlighter(Rc::new(highlight_contains));
                state
            });
            let table = cx.new(|cx| {
                TableState::new(ResultGrid::new(set), window, cx)
                    .cell_selectable(true)
                    .row_header(false)
            });
            cx.new(|_| EditorAndGridHarness { editor, table })
        })
    });
    cx.run_until_parked();
    let (window, harness) = common::finished(opening).expect("window opens");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(label(window, result_cell_id(0, 0)), "7");
        assert_eq!(label(window, result_cell_id(0, 1)), "NULL");
        assert_eq!(label(window, result_cell_id(0, 2)), r"\xcafe · 2 bytes");
        let table = harness.read(cx).table.read(cx);
        assert_eq!(table.delegate().cell_text(0, 1, cx), "7");
        assert_eq!(table.delegate().cell_text(0, 2, cx), "");
        assert_eq!(table.delegate().cell_text(0, 3, cx), r"\xcafe");
    })
    .unwrap();

    let editor = cx.read(|cx| harness.read(cx).editor.clone());
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(11..11, cx);
            state.focus(window, cx);
        });
        window.render_frame(cx);
        window.dispatch_action(Box::new(ShowCompletions), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        let menu = editor.read(cx).completion_menu_state();
        assert!(menu.open, "completion menu should open on ShowCompletions");
        let email = menu
            .items
            .iter()
            .find(|item| item.label == "public.orders.email")
            .cloned()
            .expect("schema.table.column item present");
        assert_eq!(
            email.detail.as_deref(),
            Some("text · nullable · buyer contact")
        );
        editor.update(cx, |state, cx| {
            state.insert_completion(&email, 9..11, window, cx);
        });
        assert_eq!(
            editor.read(cx).value().as_ref(),
            "SELECT o.email FROM public.orders o"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn non_live_shell_hides_new_query_until_connected(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path());
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new("c-offline"),
                    name: "offline-pg".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: Store::Postgres.config(),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-query").is_none());
        assert!(window.try_find("welcome-new-query").is_none());
    })
    .unwrap();
}

pub(crate) fn open_connected_query_tab(
    cx: &mut TestAppContext,
    dir: &std::path::Path,
    store: Store,
) -> (Fixture, Entity<SqlEditor>) {
    open_query_tab_with_config(cx, dir, store.config(), "krust-dev")
}

pub(crate) fn open_query_tab_with_config(
    cx: &mut TestAppContext,
    dir: &std::path::Path,
    config: ConnectionConfig,
    password: &str,
) -> (Fixture, Entity<SqlEditor>) {
    let fixture = open(cx, dir);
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
                    config,
                },
                PasswordChange::Set(Secret::new(password)),
                PasswordChange::Keep,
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

    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("new-query").is_some() && window.try_find("welcome-new-query").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.click("new-query", cx);
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
    });

    let sql_editor = cx.read(|cx| {
        fixture
            .shell
            .read(cx)
            .active_sql_editor()
            .expect("Query 1 tab should be active")
    });
    (fixture, sql_editor)
}

pub(crate) fn set_editor_sql(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    sql_editor: &Entity<SqlEditor>,
    sql: &str,
) {
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());
    let sql = sql.to_owned();
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_value(sql, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
}

fn sql_editor_workflow(cx: &mut TestAppContext, store: Store) {
    if !live() {
        return;
    }

    let prefix = match store {
        Store::Postgres => "p5_pg",
        Store::MariaDb => "p5_maria",
    };
    let scratch = Scratch::create_in(
        store,
        prefix,
        "id INT PRIMARY KEY, note VARCHAR(64)",
        "INSERT INTO {table} (id, note) VALUES (1, 'before'), (2, 'keep')",
    );
    let table_name = format!("{}.{}", store.schema(), scratch.name);

    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), store);
    let window = fixture.window;

    let script = format!(
        "UPDATE {table_name} SET note = 'after' WHERE id = 1;\nSELECT id, note FROM {table_name} ORDER BY id;"
    );
    set_editor_sql(cx, window, &sql_editor, &script);
    cx.update_window(window, |_, window, cx| {
        window.click("sql-run-script", cx);
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && window.try_find("sql-result-tab:1").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(label(window, "sql-result-tab:0").contains("1 row"));
        assert!(label(window, "sql-result-tab:1").contains("2 rows"));
        assert!(label(window, "sql-affected").contains("1 row affected"));
        window.click("sql-result-tab:1", cx);
        window.render_frame(cx);
        assert_eq!(label(window, result_cell_id(0, 0)), "1");
        assert_eq!(label(window, result_cell_id(0, 1)), "after");
        assert_eq!(label(window, result_cell_id(1, 0)), "2");
        assert_eq!(label(window, result_cell_id(1, 1)), "keep");
    })
    .unwrap();

    assert_eq!(
        scratch.rows("id, note", "id"),
        vec![
            vec![Some("1".into()), Some("after".into())],
            vec![Some("2".into()), Some("keep".into())],
        ]
    );

    let multi = "SELECT 111 AS val;\nSELECT 222 AS val;\nSELECT 333 AS val;";
    set_editor_sql(cx, window, &sql_editor, multi);
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());

    let third_offset = multi.find("333").unwrap();
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(third_offset..third_offset, cx);
        });
        window.render_frame(cx);
        window.click("sql-run", cx);
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "333"
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("sql-result-tab:0").is_some());
        assert!(
            window.try_find("sql-result-tab:1").is_none(),
            "Run should execute only the statement at the cursor"
        );
    })
    .unwrap();

    let sel_start = multi.find("SELECT 222").unwrap();
    let sel_end = sel_start + "SELECT 222 AS val".len();
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(sel_start..sel_end, cx);
        });
        window.render_frame(cx);
        window.click("sql-run", cx);
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "222"
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("sql-result-tab:0").is_some());
        assert!(
            window.try_find("sql-result-tab:1").is_none(),
            "Run should execute only the selected statement"
        );
    })
    .unwrap();

    let invalid = "SELECT 1;\nSELECT * FROM nonexistent_p5_table_xyz";
    set_editor_sql(cx, window, &sql_editor, invalid);
    cx.update_window(window, |_, window, cx| {
        window.click("sql-run-script", cx);
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && window.try_find("sql-error").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        let error_label = label(window, "sql-error");
        assert!(
            error_label.contains("Line 2"),
            "expected error panel to name Line 2, got: {error_label}"
        );
        assert!(
            label(window, "sql-result-tab:1").contains("line 2"),
            "expected error tab to name line 2"
        );
        let diags: Vec<_> = editor
            .read(cx)
            .diagnostics()
            .expect("code editor holds diagnostics")
            .iter()
            .cloned()
            .collect();
        assert_eq!(diags.len(), 1, "expected 1 error diagnostic");
        assert_eq!(diags[0].diagnostic.severity, DiagnosticSeverity::Error);
        assert_eq!(diags[0].diagnostic.range.start.line, 1);

        window.click("sql-error-goto", cx);
        let cursor_offset = editor.read(cx).cursor();
        assert!(
            cursor_offset >= invalid.find("SELECT * FROM").unwrap(),
            "expected cursor on line 2, offset was {cursor_offset}"
        );
    })
    .unwrap();

    let sleep_sql = match store {
        Store::Postgres => "SELECT pg_sleep(30)",
        Store::MariaDb => "SELECT SLEEP(30)",
    };
    set_editor_sql(cx, window, &sql_editor, sleep_sql);
    cx.update_window(window, |_, window, cx| {
        window.click("sql-run", cx);
    })
    .unwrap();

    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Running…"
    });
    // Let the sleep query reach the server before sending cancel.
    thread::sleep(Duration::from_millis(250));

    let cancel_started = Instant::now();
    cx.update_window(window, |_, window, cx| {
        window.click("sql-cancel", cx);
    })
    .unwrap();

    settle(cx, window, Duration::from_secs(5), |window, _| {
        label(window, "sql-status") == "Ready" && window.try_find("sql-canceled").is_some()
    });
    let cancel_elapsed = cancel_started.elapsed();
    eprintln!(
        "[p5 cancel {store:?}] canceled in {} ms",
        cancel_elapsed.as_millis()
    );
    assert!(
        cancel_elapsed < Duration::from_secs(2),
        "cancel on {store:?} took {cancel_elapsed:?} (limit 2s)"
    );

    set_editor_sql(cx, window, &sql_editor, "SELECT 42 AS answer");
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| state.focus(window, cx));
        window.render_frame(cx);
        #[cfg(target_os = "macos")]
        window.press("cmd-enter", cx);
        #[cfg(not(target_os = "macos"))]
        window.press("ctrl-enter", cx);
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "42"
    });
    cx.read(|cx| {
        assert_eq!(editor.read(cx).value().as_ref(), "SELECT 42 AS answer");
    });

    cx.update_window(window, |_, window, cx| {
        window.click("new-query", cx);
        window.render_frame(cx);
        assert!(window.try_find("tab:Query 1").is_some());
        assert!(window.try_find("tab:Query 2").is_some());
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
    });
    let second_editor = cx.read(|cx| {
        fixture
            .shell
            .read(cx)
            .active_sql_editor()
            .expect("Query 2 tab should be active")
    });
    set_editor_sql(cx, window, &second_editor, "SELECT 99 AS from_tab_two");
    cx.update_window(window, |_, window, cx| {
        window.click("sql-run", cx);
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "99"
    });
    cx.update_window(window, |_, window, cx| {
        window.click("tab:Query 1", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let history_path = QueryHistory::path_for(dir.path(), &ConnectionId::new("c-local-dev"));
    assert!(
        history_path.exists(),
        "expected history file at {}",
        history_path.display()
    );
    let persisted = QueryHistory::load(history_path);
    assert!(
        persisted.entries().len() >= 7,
        "expected at least 7 recorded runs across both tabs, found {}",
        persisted.entries().len()
    );
    assert!(
        persisted
            .entries()
            .iter()
            .any(|entry| entry.sql == "SELECT 99 AS from_tab_two"),
        "second tab query should be recorded without overwriting tab 1 history"
    );
    let target_idx = persisted
        .entries()
        .iter()
        .position(|entry| entry.sql == "SELECT 222 AS val")
        .expect("earlier selection query present in history");
    let target_id = format!("sql-history-item:{target_idx}");

    cx.update_window(window, |_, window, cx| {
        window.click("sql-history", cx);
        window.render_frame(cx);
        assert!(window.try_find(target_id.clone()).is_some());
        window.click(target_id, cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), "SELECT 222 AS val");
    })
    .unwrap();
}

#[gpui_kit::test]
fn postgres_sql_editor_runs_errors_cancels_and_records_history(cx: &mut TestAppContext) {
    sql_editor_workflow(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_sql_editor_runs_errors_cancels_and_records_history(cx: &mut TestAppContext) {
    sql_editor_workflow(cx, Store::MariaDb);
}

fn unique_tag() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000
}

fn mariadb_root_config(
    database: Option<&str>,
    shown_schemas: Option<BTreeSet<String>>,
) -> SqlConfig {
    SqlConfig {
        port: 13306,
        user: "root".into(),
        database: database.map(str::to_owned),
        shown_schemas,
        ..common::dev_postgres()
    }
}

struct MariaDbScratch {
    names: Vec<String>,
    driver: Arc<dyn SqlDriver>,
}

impl MariaDbScratch {
    fn create(suffixes: &[&str]) -> Self {
        let prefix = format!("f8_{}_{}", std::process::id(), unique_tag());
        let config = mariadb_root_config(None, None);
        let driver = common::block(async move {
            let driver =
                MariaDbDriver::connect(&config, Some(&Secret::new("krust-dev-root"))).await?;
            Ok::<_, krust_core::sql::SqlError>(Arc::new(driver) as Arc<dyn SqlDriver>)
        })
        .unwrap_or_else(|error| panic!("connect to dev MariaDB as root: {error}"));
        let scratch = Self {
            names: suffixes.iter().map(|s| format!("{prefix}_{s}")).collect(),
            driver,
        };
        for name in &scratch.names {
            scratch.run(&format!("CREATE DATABASE {}", scratch.quote(name)));
        }
        scratch
    }

    fn quote(&self, ident: &str) -> String {
        self.driver.dialect().quote_ident(ident)
    }

    fn run(&self, sql: &str) {
        let driver = self.driver.clone();
        let sql = sql.to_owned();
        common::block(async move { driver.execute(&sql).await }).expect("scratch statement runs");
    }
}

impl Drop for MariaDbScratch {
    fn drop(&mut self) {
        for name in &self.names {
            let sql = format!("DROP DATABASE IF EXISTS {}", self.quote(name));
            let driver = self.driver.clone();
            if let Err(error) = common::block(async move { driver.execute(&sql).await }) {
                eprintln!("could not drop MariaDB scratch database {name}: {error}");
            }
        }
    }
}

struct PostgresScratch {
    schemas: Vec<String>,
    databases: Vec<String>,
    driver: Arc<dyn SqlDriver>,
}

impl PostgresScratch {
    fn connect() -> Self {
        let config = common::dev_postgres();
        let driver = common::block(async move {
            let driver = PgDriver::connect(&config, Some(&Secret::new("krust-dev"))).await?;
            Ok::<_, krust_core::sql::SqlError>(Arc::new(driver) as Arc<dyn SqlDriver>)
        })
        .unwrap_or_else(|error| panic!("connect to dev Postgres: {error}"));
        Self {
            schemas: Vec::new(),
            databases: Vec::new(),
            driver,
        }
    }

    fn quote(&self, ident: &str) -> String {
        self.driver.dialect().quote_ident(ident)
    }

    fn create_schema(&mut self, suffix: &str) -> String {
        let name = format!("f8_{}_{}_{suffix}", std::process::id(), unique_tag());
        let sql = format!("CREATE SCHEMA {}", self.quote(&name));
        self.run(&sql);
        self.schemas.push(name.clone());
        name
    }

    fn create_database(&mut self, suffix: &str) -> String {
        let name = format!("f8_{}_{}_{suffix}", std::process::id(), unique_tag());
        let sql = format!("CREATE DATABASE {}", self.quote(&name));
        self.run(&sql);
        self.databases.push(name.clone());
        name
    }

    fn run(&self, sql: &str) {
        let driver = self.driver.clone();
        let sql = sql.to_owned();
        common::block(async move { driver.execute(&sql).await }).expect("scratch statement runs");
    }

    fn run_in_database(&self, database: &str, sql: &str) {
        let config = SqlConfig {
            database: Some(database.to_owned()),
            ..common::dev_postgres()
        };
        let sql = sql.to_owned();
        common::block(async move {
            let driver = PgDriver::connect(&config, Some(&Secret::new("krust-dev"))).await?;
            driver.execute(&sql).await?;
            Ok::<_, krust_core::sql::SqlError>(())
        })
        .expect("scratch database statement runs");
    }
}

impl Drop for PostgresScratch {
    fn drop(&mut self) {
        for name in &self.databases {
            let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.quote(name));
            let driver = self.driver.clone();
            if let Err(error) = common::block(async move { driver.execute(&sql).await }) {
                eprintln!("could not drop Postgres scratch database {name}: {error}");
            }
        }
        for name in &self.schemas {
            let sql = format!("DROP SCHEMA IF EXISTS {} CASCADE", self.quote(name));
            let driver = self.driver.clone();
            if let Err(error) = common::block(async move { driver.execute(&sql).await }) {
                eprintln!("could not drop Postgres scratch schema {name}: {error}");
            }
        }
    }
}

fn select_value(window: &Window, id: impl Into<ElementId>) -> String {
    window
        .find(id.into())
        .value()
        .unwrap_or_default()
        .to_owned()
}

fn pick_context_item(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    trigger_id: &'static str,
    target: &str,
    excluded: Option<&str>,
) {
    let option_prefix = match trigger_id {
        "sql-db-select" => "sql-db-option",
        "sql-schema-select" => "sql-schema-option",
        other => panic!("unexpected context selector id: {other}"),
    };
    cx.update_window(window, |_, window, cx| {
        window.click(trigger_id, cx);
        window.render_frame(cx);
        if let Some(excluded) = excluded {
            assert!(
                window
                    .try_find(format!("{option_prefix}:{excluded}"))
                    .is_none(),
                "{excluded} should not appear in {trigger_id}"
            );
        }
        window.input(target, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("{option_prefix}:{target}"))
                .is_some(),
            "typing {target:?} in {trigger_id} should keep {target:?} visible"
        );
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn completion_labels(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    sql_editor: &Entity<SqlEditor>,
    sql: &str,
) -> Vec<String> {
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());
    // A `|` marks the caret; without one it goes at the end.
    let (sql, caret) = match sql.find('|') {
        Some(at) => (sql.replacen('|', "", 1), at),
        None => (sql.to_owned(), sql.len()),
    };
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_value(sql, window, cx);
            state.set_selected_range(caret..caret, cx);
            state.focus(window, cx);
        });
        window.render_frame(cx);
        window.dispatch_action(Box::new(ShowCompletions), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        editor
            .read(cx)
            .completion_menu_state()
            .items
            .iter()
            .map(|item| item.label.clone())
            .collect()
    })
}

fn wait_for_completion_label(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    sql_editor: &Entity<SqlEditor>,
    sql: &str,
    expected_label: &str,
) {
    let deadline = Instant::now() + LIVE_WAIT;
    loop {
        let labels = completion_labels(cx, window, sql_editor, sql);
        if labels.iter().any(|l| l == expected_label) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for completion {expected_label:?} in {labels:?}"
        );
        thread::sleep(Duration::from_millis(25));
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn mariadb_editor_filters_catalog_and_switches_focused_database(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = MariaDbScratch::create(&["a", "b", "hidden"]);
    let (db_a, db_b, db_hidden) = (
        scratch.names[0].clone(),
        scratch.names[1].clone(),
        scratch.names[2].clone(),
    );
    let (qa, qb, qh) = (
        scratch.quote(&db_a),
        scratch.quote(&db_b),
        scratch.quote(&db_hidden),
    );
    scratch.run(&format!(
        "CREATE TABLE {qa}.orders_a (id INT PRIMARY KEY, note VARCHAR(32))"
    ));
    scratch.run(&format!("INSERT INTO {qa}.orders_a VALUES (1, 'from_a')"));
    scratch.run(&format!(
        "CREATE TABLE {qb}.items_b (id INT PRIMARY KEY, label VARCHAR(32))"
    ));
    scratch.run(&format!("INSERT INTO {qb}.items_b VALUES (1, 'from_b')"));
    scratch.run(&format!(
        "CREATE TABLE {qh}.secret_tbl (id INT PRIMARY KEY, secret_col VARCHAR(32))"
    ));

    let shown = BTreeSet::from([db_a.clone(), db_b.clone()]);
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_query_tab_with_config(
        cx,
        dir.path(),
        ConnectionConfig::MariaDb(mariadb_root_config(None, Some(shown))),
        "krust-dev-root",
    );
    let window = fixture.window;

    cx.update_window(window, |_, window, _| {
        assert_eq!(select_value(window, "sql-db-select"), "No database");
        assert!(window.try_find("sql-schema-select").is_none());
    })
    .unwrap();

    // Hidden DB must not appear in completions before Show all.
    let hidden_labels = completion_labels(cx, window, &sql_editor, "SELECT * FROM secret_");
    let hidden_label = format!("{db_hidden}.secret_tbl");
    assert!(
        !hidden_labels.iter().any(|l| l == &hidden_label),
        "hidden DB table must be filtered from completions: {hidden_labels:?}"
    );

    // Pick db_a from the database selector (asserting hidden DB is absent) and run unqualified SQL.
    pick_context_item(cx, window, "sql-db-select", &db_a, Some(&db_hidden));
    settle(cx, window, LIVE_WAIT, |window, _| {
        select_value(window, "sql-db-select") == db_a && label(window, "sql-status") == "Ready"
    });

    let a_labels = completion_labels(cx, window, &sql_editor, "SELECT * FROM orders_");
    assert!(
        a_labels.iter().any(|l| l == &format!("{db_a}.orders_a")),
        "expected {db_a}.orders_a in completions: {a_labels:?}"
    );

    set_editor_sql(cx, window, &sql_editor, "SELECT note FROM orders_a");
    cx.update_window(window, |_, window, cx| window.click("sql-run", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "from_a"
    });

    // Switch focused database to db_b and run unqualified query against items_b.
    pick_context_item(cx, window, "sql-db-select", &db_b, Some(&db_hidden));
    settle(cx, window, LIVE_WAIT, |window, _| {
        select_value(window, "sql-db-select") == db_b && label(window, "sql-status") == "Ready"
    });

    set_editor_sql(cx, window, &sql_editor, "SELECT label FROM items_b");
    cx.update_window(window, |_, window, cx| window.click("sql-run", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "from_b"
    });

    // Clicking "Show all" in the sidebar brings the hidden DB into editor completions live.
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("tree-show-all").is_some()
    });
    cx.update_window(window, |_, window, cx| window.click("tree-show-all", cx))
        .unwrap();
    wait_for_completion_label(
        cx,
        window,
        &sql_editor,
        "SELECT * FROM secret_",
        &hidden_label,
    );
}

#[gpui_kit::test]
fn mariadb_editor_auto_selects_single_shown_database(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = MariaDbScratch::create(&["only", "hidden"]);
    let db_only = scratch.names[0].clone();
    let q_only = scratch.quote(&db_only);
    scratch.run(&format!(
        "CREATE TABLE {q_only}.tasklist (id INT PRIMARY KEY, title VARCHAR(32))"
    ));
    scratch.run(&format!(
        "INSERT INTO {q_only}.tasklist VALUES (1, 'auto_selected')"
    ));

    let shown = BTreeSet::from([db_only.clone()]);
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_query_tab_with_config(
        cx,
        dir.path(),
        ConnectionConfig::MariaDb(mariadb_root_config(None, Some(shown))),
        "krust-dev-root",
    );
    let window = fixture.window;

    cx.update_window(window, |_, window, _| {
        assert_eq!(select_value(window, "sql-db-select"), db_only);
    })
    .unwrap();

    set_editor_sql(cx, window, &sql_editor, "SELECT title FROM tasklist");
    cx.update_window(window, |_, window, cx| window.click("sql-run", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
            && label(window, result_cell_id(0, 0)) == "auto_selected"
    });
}

#[gpui_kit::test]
fn postgres_editor_switches_database_and_schema_and_filters_schemas(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let mut scratch = PostgresScratch::connect();
    let s_shown = scratch.create_schema("shown");
    let s_hidden = scratch.create_schema("hidden");
    let db_other = scratch.create_database("other");

    let q_shown = scratch.quote(&s_shown);
    let q_hidden = scratch.quote(&s_hidden);
    // Create 202 earlier tables (`a001`..`a202`) so `orders_pg` is past table #200.
    scratch.run(&format!(
        "DO $$ BEGIN
            FOR i IN 1..202 LOOP
                EXECUTE format('CREATE TABLE {q_shown}.a%s (id INT PRIMARY KEY)', lpad(i::text, 3, '0'));
            END LOOP;
        END $$;"
    ));
    scratch.run(&format!(
        "CREATE TABLE {q_shown}.orders_pg (id INT PRIMARY KEY, f8_note TEXT)"
    ));
    scratch.run(&format!(
        "INSERT INTO {q_shown}.orders_pg VALUES (1, 'from_schema')"
    ));
    scratch.run(&format!(
        "CREATE TABLE {q_hidden}.secret_pg (id INT PRIMARY KEY, secret_col TEXT)"
    ));
    scratch.run_in_database(
        &db_other,
        "CREATE TABLE public.other_tbl (id INT PRIMARY KEY, tag TEXT)",
    );
    scratch.run_in_database(
        &db_other,
        "INSERT INTO public.other_tbl VALUES (1, 'from_other_db')",
    );

    let mut cfg = common::dev_postgres();
    cfg.shown_schemas = Some(BTreeSet::from(["public".to_owned(), s_shown.clone()]));
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) =
        open_query_tab_with_config(cx, dir.path(), ConnectionConfig::Postgres(cfg), "krust-dev");
    let window = fixture.window;

    cx.update_window(window, |_, window, _| {
        assert_eq!(select_value(window, "sql-db-select"), "krust");
        assert_eq!(select_value(window, "sql-schema-select"), "public");
    })
    .unwrap();

    // Hidden schema must stay out of completions, and table #203 columns must be present.
    let hidden_labels = completion_labels(cx, window, &sql_editor, "SELECT * FROM secret_");
    assert!(
        !hidden_labels
            .iter()
            .any(|l| l == &format!("{s_hidden}.secret_pg")),
        "hidden schema must stay out of completions: {hidden_labels:?}"
    );
    let col_labels = completion_labels(cx, window, &sql_editor, "SELECT o.f8_| FROM orders_pg o");
    assert!(
        col_labels
            .iter()
            .any(|l| l == &format!("{s_shown}.orders_pg.f8_note")),
        "expected column completion past table #200: {col_labels:?}"
    );

    // Switch focused schema to s_shown and run unqualified query.
    pick_context_item(cx, window, "sql-schema-select", &s_shown, Some(&s_hidden));
    settle(cx, window, LIVE_WAIT, |window, _| {
        select_value(window, "sql-schema-select") == s_shown
            && label(window, "sql-status") == "Ready"
    });

    set_editor_sql(cx, window, &sql_editor, "SELECT f8_note FROM orders_pg");
    cx.update_window(window, |_, window, cx| window.click("sql-run", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
            && label(window, result_cell_id(0, 0)) == "from_schema"
    });

    // Switch focused database to db_other, verify schema resets to public, catalog reloads, and query runs on db_other.
    pick_context_item(cx, window, "sql-db-select", &db_other, None);
    settle(cx, window, LIVE_WAIT, |window, _| {
        select_value(window, "sql-db-select") == db_other && label(window, "sql-status") == "Ready"
    });

    cx.update_window(window, |_, window, _| {
        assert_eq!(select_value(window, "sql-schema-select"), "public");
    })
    .unwrap();
    let other_labels = completion_labels(cx, window, &sql_editor, "SELECT * FROM other_");
    assert!(
        other_labels.iter().any(|l| l == "public.other_tbl"),
        "expected public.other_tbl in {db_other} completions: {other_labels:?}"
    );

    set_editor_sql(
        cx,
        window,
        &sql_editor,
        "SELECT current_database(), tag FROM other_tbl",
    );
    cx.update_window(window, |_, window, cx| window.click("sql-run", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
            && label(window, result_cell_id(0, 0)) == db_other
            && label(window, result_cell_id(0, 1)) == "from_other_db"
    });
}

/// Focuses the query editor with the caret at the end and types `text` key
/// by key, as a person would.
pub(crate) fn type_into_editor(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    sql_editor: &Entity<SqlEditor>,
    text: &str,
) {
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |state, cx| {
            let end = state.text().len();
            state.set_selected_range(end..end, cx);
            state.focus(window, cx);
        });
        window.render_frame(cx);
        window.input(text, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn wait_for_open_menu_with(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    sql_editor: &Entity<SqlEditor>,
    expected_label: &str,
) {
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());
    settle(cx, window, LIVE_WAIT, |_, cx| {
        let menu = editor.read(cx).completion_menu_state();
        menu.open && menu.items.iter().any(|item| item.label == expected_label)
    });
}

fn editor_value(cx: &mut TestAppContext, sql_editor: &Entity<SqlEditor>) -> String {
    cx.read(|cx| sql_editor.read(cx).editor().read(cx).value().to_string())
}

fn press_keys(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &[&str]) {
    for key in keys {
        cx.update_window(window, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn postgres_tab_and_enter_accept_completions_from_the_keyboard(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    let window = fixture.window;

    type_into_editor(cx, window, &sql_editor, "SELECT * FROM type_matr");
    wait_for_open_menu_with(cx, window, &sql_editor, "public.type_matrix");
    press_keys(cx, window, &["enter"]);
    assert_eq!(editor_value(cx, &sql_editor), "SELECT * FROM type_matrix");

    type_into_editor(cx, window, &sql_editor, " WHERE c_bigi");
    wait_for_open_menu_with(cx, window, &sql_editor, "public.type_matrix.c_bigint");
    press_keys(cx, window, &["tab"]);
    assert_eq!(
        editor_value(cx, &sql_editor),
        "SELECT * FROM type_matrix WHERE c_bigint"
    );

    // With the menu closed, Tab still indents and Enter still breaks the line.
    press_keys(cx, window, &["escape", "enter", "tab"]);
    assert_eq!(
        editor_value(cx, &sql_editor),
        "SELECT * FROM type_matrix WHERE c_bigint\n  "
    );
}

#[gpui_kit::test]
fn mariadb_table_completion_inserts_bare_name_only_in_the_focused_database(
    cx: &mut TestAppContext,
) {
    if !live() {
        return;
    }
    let scratch = MariaDbScratch::create(&["a", "b"]);
    let (db_a, db_b) = (scratch.names[0].clone(), scratch.names[1].clone());
    let (qa, qb) = (scratch.quote(&db_a), scratch.quote(&db_b));
    scratch.run(&format!("CREATE TABLE {qa}.orders_a (id INT PRIMARY KEY)"));
    scratch.run(&format!(
        "CREATE TABLE {qb}.items_b (id INT PRIMARY KEY, label VARCHAR(32))"
    ));
    scratch.run(&format!("INSERT INTO {qb}.items_b VALUES (1, 'from_b')"));

    let shown = BTreeSet::from([db_a.clone(), db_b.clone()]);
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_query_tab_with_config(
        cx,
        dir.path(),
        ConnectionConfig::MariaDb(mariadb_root_config(None, Some(shown))),
        "krust-dev-root",
    );
    let window = fixture.window;

    // No database selected: the table goes in as db.table.
    set_editor_sql(cx, window, &sql_editor, "");
    type_into_editor(cx, window, &sql_editor, "SELECT * FROM orders_");
    wait_for_open_menu_with(cx, window, &sql_editor, &format!("{db_a}.orders_a"));
    press_keys(cx, window, &["enter"]);
    assert_eq!(
        editor_value(cx, &sql_editor),
        format!("SELECT * FROM {db_a}.orders_a")
    );

    // With db_a focused, its table goes in bare; db_b's stays qualified.
    pick_context_item(cx, window, "sql-db-select", &db_a, None);
    settle(cx, window, LIVE_WAIT, |window, _| {
        select_value(window, "sql-db-select") == db_a && label(window, "sql-status") == "Ready"
    });
    set_editor_sql(cx, window, &sql_editor, "");
    type_into_editor(cx, window, &sql_editor, "SELECT * FROM orders_");
    wait_for_open_menu_with(cx, window, &sql_editor, &format!("{db_a}.orders_a"));
    press_keys(cx, window, &["tab"]);
    assert_eq!(editor_value(cx, &sql_editor), "SELECT * FROM orders_a");

    set_editor_sql(cx, window, &sql_editor, "");
    type_into_editor(cx, window, &sql_editor, "SELECT label FROM items_");
    wait_for_open_menu_with(cx, window, &sql_editor, &format!("{db_b}.items_b"));
    press_keys(cx, window, &["enter"]);
    assert_eq!(
        editor_value(cx, &sql_editor),
        format!("SELECT label FROM {db_b}.items_b")
    );
    // The inserted name runs from db_a without switching databases.
    cx.update_window(window, |_, window, cx| window.click("sql-run", cx))
        .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready" && label(window, result_cell_id(0, 0)) == "from_b"
    });
}

#[gpui_kit::test]
fn postgres_keyword_uppercasing_turns_off_in_settings_and_stays_off(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    let window = fixture.window;

    type_into_editor(cx, window, &sql_editor, "select ");
    assert_eq!(editor_value(cx, &sql_editor), "SELECT ", "on by default");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("open-settings", cx);
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("settings-uppercase-keywords").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window
            .within("dialog")
            .click("settings-uppercase-keywords", cx);
        window.within("dialog").click("settings-close", cx);
    })
    .unwrap();
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });

    set_editor_sql(cx, window, &sql_editor, "");
    type_into_editor(cx, window, &sql_editor, "select ");
    assert_eq!(editor_value(cx, &sql_editor), "select ");

    // The next start reads the choice back from the config folder.
    let restarted = cx.update(|cx| {
        let store = ConnectionStore::open(dir.path(), Arc::new(MemorySecrets::default()));
        app::AppState::with_known_hosts(store, KnownHosts::new(dir.path().join("known_hosts")), cx)
    });
    assert!(!cx.read(|cx| restarted.preferences.read(cx).uppercase_keywords));
}

#[gpui_kit::test]
fn postgres_editor_offers_statement_keywords_uppercases_keywords_and_toggles_comments(
    cx: &mut TestAppContext,
) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    let window = fixture.window;

    // An empty editor offers statement keywords, not columns.
    wait_for_completion_label(cx, window, &sql_editor, "", "SELECT");
    let labels = completion_labels(cx, window, &sql_editor, "");
    for kw in ["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "CREATE"] {
        assert!(labels.iter().any(|l| l == kw), "{kw} missing: {labels:?}");
    }
    assert!(
        labels
            .iter()
            .all(|l| l.chars().all(|c| c.is_ascii_uppercase())),
        "only keywords at statement start: {labels:?}"
    );

    // Keywords turn upper case as they are typed; strings, and the column
    // and table names, stay as typed.
    set_editor_sql(cx, window, &sql_editor, "");
    type_into_editor(
        cx,
        window,
        &sql_editor,
        "select c_text from type_matrix where c_text = 'select from' and id = 1",
    );
    press_keys(cx, window, &["escape"]);
    assert_eq!(
        editor_value(cx, &sql_editor),
        "SELECT c_text FROM type_matrix WHERE c_text = 'select from' AND id = 1"
    );
    let menu_open = cx.read(|cx| {
        sql_editor
            .read(cx)
            .editor()
            .read(cx)
            .completion_menu_state()
            .open
    });
    assert!(!menu_open, "upper-casing must not leave a menu open");

    // Ctrl+/ comments the caret's line and uncomments it again.
    #[cfg(target_os = "macos")]
    const TOGGLE: &str = "cmd-/";
    #[cfg(not(target_os = "macos"))]
    const TOGGLE: &str = "ctrl-/";
    set_editor_sql(cx, window, &sql_editor, "SELECT 1;\n  SELECT 2;");
    type_into_editor(cx, window, &sql_editor, "");
    press_keys(cx, window, &[TOGGLE]);
    assert_eq!(editor_value(cx, &sql_editor), "SELECT 1;\n  -- SELECT 2;");
    press_keys(cx, window, &[TOGGLE]);
    assert_eq!(editor_value(cx, &sql_editor), "SELECT 1;\n  SELECT 2;");

    // A selection across both lines comments both.
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());
    cx.update_window(window, |_, _, cx| {
        editor.update(cx, |state, cx| {
            let end = state.text().len();
            state.set_selected_range(0..end, cx);
        })
    })
    .unwrap();
    press_keys(cx, window, &[TOGGLE]);
    assert_eq!(
        editor_value(cx, &sql_editor),
        "-- SELECT 1;\n--   SELECT 2;"
    );
}

#[gpui_kit::test]
fn sql_editor_multi_cursor_line_and_goto_shortcuts(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    let window = fixture.window;
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());

    let primary = |k: &str| {
        if cfg!(target_os = "macos") {
            format!("cmd-{k}")
        } else {
            format!("ctrl-{k}")
        }
    };
    let next_occ = primary("d");
    let all_occ = primary("shift-l");
    let sel_line = primary("l");
    let del_line = primary("shift-k");
    let copy_key = primary("c");
    let cut_key = primary("x");
    let goto_key = primary("g");

    let set_cursor = |cx: &mut TestAppContext, offset: usize| {
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(offset..offset, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
    };

    // 1. Ctrl+D three times on `id` selects all 3 whole-word occurrences (skipping `user_id`),
    // and typing replaces all three simultaneously.
    set_editor_sql(
        cx,
        window,
        &sql_editor,
        "select id, user_id from t where id = 1 and id > 0",
    );
    set_cursor(cx, 7);
    press_keys(cx, window, &[&next_occ, &next_occ, &next_occ]);
    let sel_count = cx.read(|cx| editor.read(cx).selections().len());
    assert_eq!(sel_count, 3, "Ctrl+D three times should yield 3 selections");
    cx.update_window(window, |_, window, cx| window.input("pk", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        editor_value(cx, &sql_editor),
        "select pk, user_id from t where pk = 1 and pk > 0"
    );

    // 2. Ctrl+Shift+L selects all occurrences of word at cursor.
    set_editor_sql(cx, window, &sql_editor, "a + a + ab + a");
    set_cursor(cx, 0);
    press_keys(cx, window, &[&all_occ]);
    assert_eq!(cx.read(|cx| editor.read(cx).selections().len()), 3);
    cx.update_window(window, |_, window, cx| window.input("x", cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(editor_value(cx, &sql_editor), "x + x + ab + x");

    // 3. Ctrl+L selects line and repeats to extend to the next line.
    set_editor_sql(cx, window, &sql_editor, "one\ntwo\nthree");
    set_cursor(cx, 1);
    press_keys(cx, window, &[&sel_line]);
    assert_eq!(cx.read(|cx| editor.read(cx).selected_range()), 0..4);
    press_keys(cx, window, &[&sel_line]);
    assert_eq!(cx.read(|cx| editor.read(cx).selected_range()), 0..8);

    // 4. Ctrl+Shift+K deletes the current line.
    set_cursor(cx, 5);
    press_keys(cx, window, &[&del_line]);
    assert_eq!(editor_value(cx, &sql_editor), "one\nthree");

    // 5. Alt+Up / Alt+Down move lines.
    set_editor_sql(cx, window, &sql_editor, "one\ntwo\nthree");
    set_cursor(cx, 5);
    press_keys(cx, window, &["alt-up"]);
    assert_eq!(editor_value(cx, &sql_editor), "two\none\nthree");
    press_keys(cx, window, &["alt-down"]);
    assert_eq!(editor_value(cx, &sql_editor), "one\ntwo\nthree");

    // 6. Shift+Alt+Down / Shift+Alt+Up copy lines.
    set_cursor(cx, 5);
    press_keys(cx, window, &["shift-alt-down"]);
    assert_eq!(editor_value(cx, &sql_editor), "one\ntwo\ntwo\nthree");
    press_keys(cx, window, &["shift-alt-up"]);
    assert_eq!(editor_value(cx, &sql_editor), "one\ntwo\ntwo\ntwo\nthree");

    // 7. Ctrl+C and Ctrl+X with empty selection copy/cut the whole current line.
    set_editor_sql(cx, window, &sql_editor, "first\nsecond\nthird");
    set_cursor(cx, 8);
    press_keys(cx, window, &[&copy_key]);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("second\n".into())
    );
    assert_eq!(editor_value(cx, &sql_editor), "first\nsecond\nthird");
    press_keys(cx, window, &[&cut_key]);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("second\n".into())
    );
    assert_eq!(editor_value(cx, &sql_editor), "first\nthird");

    // 8. Ctrl+G opens Go to line, jumping to line 3 col 2.
    set_editor_sql(cx, window, &sql_editor, "l1\nl2\nl3_target\nl4");
    set_cursor(cx, 0);
    press_keys(cx, window, &[&goto_key]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("sql-goto-line-input").is_some()
    });
    cx.update_window(window, |_, window, cx| window.input("3:3", cx))
        .unwrap();
    cx.run_until_parked();
    press_keys(cx, window, &["enter"]);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("sql-goto-line-bar").is_none()
    });
    let pos = cx.read(|cx| editor.read(cx).cursor_position());
    assert_eq!(pos.line, 2);
    assert_eq!(pos.character, 2);
}
