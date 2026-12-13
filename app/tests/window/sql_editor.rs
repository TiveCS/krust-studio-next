//! Window tests for the SQL editor (P5, DoD step 4 on Postgres and MariaDB).

use std::{
    rc::Rc,
    sync::{Arc, RwLock},
    thread,
    time::{Duration, Instant},
};

use app::sql_editor::{
    SqlEditor,
    completion::SqlCompletionProvider,
    results::{ResultGrid, result_cell_id},
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, WindowOptions,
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
    connections::PasswordChange,
    model::{Cell, ColorPreset, Column, ColumnKind, Connection, ConnectionId, ResultSet, Secret},
    sql::{
        ColumnInfo, Dialect, TableKind,
        query::{CatalogTable, QueryHistory, SchemaCatalog},
    },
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
            }],
        }],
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

    // Verify ResultGrid renders deterministic cell IDs and NULL copies as empty text.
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

    // Trigger completions at `o.em` (byte 11) and verify schema-qualified item + insertion.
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

fn open_connected_query_tab(
    cx: &mut TestAppContext,
    dir: &std::path::Path,
    store: Store,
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
                    config: store.config(),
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

fn set_editor_sql(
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

    // 1. Multi-statement script: UPDATE + SELECT via "Run script".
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
        // Tab 0 is active first and shows the affected row count.
        assert!(label(window, "sql-affected").contains("1 row affected"));
        // Switch to tab 1 and verify the updated value in the result grid.
        window.click("sql-result-tab:1", cx);
        window.render_frame(cx);
        assert_eq!(label(window, result_cell_id(0, 0)), "1");
        assert_eq!(label(window, result_cell_id(0, 1)), "after");
        assert_eq!(label(window, result_cell_id(1, 0)), "2");
        assert_eq!(label(window, result_cell_id(1, 1)), "keep");
    })
    .unwrap();

    // Direct DB verification via a separate connection.
    assert_eq!(
        scratch.rows("id, note", "id"),
        vec![
            vec![Some("1".into()), Some("after".into())],
            vec![Some("2".into()), Some("keep".into())],
        ]
    );

    // 2. Single-statement execution at cursor AND selection execution via "Run".
    let multi = "SELECT 111 AS val;\nSELECT 222 AS val;\nSELECT 333 AS val;";
    set_editor_sql(cx, window, &sql_editor, multi);
    let editor = cx.read(|cx| sql_editor.read(cx).editor().clone());

    // 2a. Cursor inside statement 3 (no selection) runs only statement 3.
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

    // 2b. Selecting statement 2 runs only the selection.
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

    // 3. Invalid SQL on line 2 -> error panel names line 2 + editor diagnostic at line 1 (0-based).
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

        // Clicking "Go to line 2" moves cursor onto line 2 (0-based line 1).
        window.click("sql-error-goto", cx);
        let cursor_offset = editor.read(cx).cursor();
        assert!(
            cursor_offset >= invalid.find("SELECT * FROM").unwrap(),
            "expected cursor on line 2, offset was {cursor_offset}"
        );
    })
    .unwrap();

    // 4. DoD step 4 cancel check: pg_sleep(30) / SLEEP(30) stops within 2 seconds,
    //    and the same tab keeps working afterward.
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

    // Same tab still runs a fresh query right after cancellation, via keyboard shortcut (Ctrl/Cmd+Enter).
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
    // Pressing Ctrl/Cmd+Enter must not have inserted a newline into the editor.
    cx.read(|cx| {
        assert_eq!(editor.read(cx).value().as_ref(), "SELECT 42 AS answer");
    });

    // Opening a second query tab increments the tab title to "Query 2".
    cx.update_window(window, |_, window, cx| {
        window.click("new-query", cx);
        window.render_frame(cx);
        assert!(window.try_find("tab:Query 1").is_some());
        assert!(window.try_find("tab:Query 2").is_some());
        // Switch back to Query 1 for history verification.
        window.click("tab:Query 1", cx);
        window.render_frame(cx);
    })
    .unwrap();

    // 5. History persisted to <KRUST_CONFIG_DIR>/history/<id>.json and restores into editor.
    let history_path = QueryHistory::path_for(dir.path(), &ConnectionId::new("c-local-dev"));
    assert!(
        history_path.exists(),
        "expected history file at {}",
        history_path.display()
    );
    let persisted = QueryHistory::load(history_path);
    assert!(
        persisted.entries().len() >= 6,
        "expected at least 6 recorded runs, found {}",
        persisted.entries().len()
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
