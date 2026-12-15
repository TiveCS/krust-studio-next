use std::{
    collections::BTreeSet,
    env,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use krust_core::{
    connections::{Session, connect},
    model::{Cell, ConnectionConfig, Secret, SqlConfig, TlsMode},
    sql::{
        Dialect, Outcome, SqlDriver, SqlError, TableKind,
        mariadb::MariaDbDriver,
        postgres::PgDriver,
        query::{CandidateKind, SchemaCatalog, locate_error, split_statements, suggest},
    },
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Store {
    Postgres,
    MariaDb,
}

impl Store {
    fn config(self) -> ConnectionConfig {
        let sql = SqlConfig {
            host: "127.0.0.1".into(),
            port: match self {
                Self::Postgres => 15432,
                Self::MariaDb => 13306,
            },
            user: "krust".into(),
            database: Some("krust".into()),
            tls: TlsMode::Disable,
            ca_file: None,
            ssh: None,
            shown_schemas: None,
        };
        match self {
            Self::Postgres => ConnectionConfig::Postgres(sql),
            Self::MariaDb => ConnectionConfig::MariaDb(sql),
        }
    }

    fn admin_sql_config(self) -> (SqlConfig, Secret) {
        match self {
            Self::Postgres => (
                SqlConfig {
                    host: "127.0.0.1".into(),
                    port: 15432,
                    user: "krust".into(),
                    database: Some("krust".into()),
                    tls: TlsMode::Disable,
                    ca_file: None,
                    ssh: None,
                    shown_schemas: None,
                },
                Secret::new("krust-dev"),
            ),
            Self::MariaDb => (
                SqlConfig {
                    host: "127.0.0.1".into(),
                    port: 13306,
                    user: "root".into(),
                    database: None,
                    tls: TlsMode::Disable,
                    ca_file: None,
                    ssh: None,
                    shown_schemas: None,
                },
                Secret::new("krust-dev-root"),
            ),
        }
    }

    fn dialect(self) -> Dialect {
        match self {
            Self::Postgres => Dialect::Postgres,
            Self::MariaDb => Dialect::MariaDb,
        }
    }

    fn schema(self) -> &'static str {
        match self {
            Self::Postgres => "public",
            Self::MariaDb => "krust",
        }
    }

    fn sleep_sql(self) -> &'static str {
        match self {
            Self::Postgres => "SELECT pg_sleep(30)",
            Self::MariaDb => "SELECT SLEEP(30)",
        }
    }
}

fn scratch_name(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("p5_{prefix}_{}_{}", std::process::id(), nanos)
}

fn first_text(outcomes: &[Outcome]) -> String {
    match outcomes.first() {
        Some(Outcome::Rows(rows)) if !rows.is_empty() => match &rows.row(0)[0] {
            Cell::Text(text) => text.clone(),
            other => panic!("expected text cell, got {other:?}"),
        },
        other => panic!("expected row outcome, got {other:?}"),
    }
}

async fn query_session_isolates_transactions_and_runs_select_and_update(store: Store) {
    if !live() {
        return;
    }

    let config = store.config();
    let password = Secret::new("krust-dev");
    let connected = connect(&config, Some(&password), None, None)
        .await
        .expect("connect main session");
    let Session::Sql(main_driver) = &connected.session else {
        panic!("expected a SQL session");
    };
    let query_session = connected
        .open_sql_driver(&config, Some(&password))
        .await
        .expect("open dedicated SQL editor session");
    let editor = query_session.driver();

    let scratch = scratch_name("scratch");
    let temp = scratch_name("tmp");
    let quoted_scratch = store.dialect().quote_ident(&scratch);
    let quoted_temp = store.dialect().quote_ident(&temp);

    editor
        .execute(&format!(
            "CREATE TABLE {quoted_scratch} (id INT PRIMARY KEY, label VARCHAR(64))"
        ))
        .await
        .unwrap();

    let run = tokio::spawn({
        let editor = editor.clone();
        let main_driver = main_driver.clone();
        let quoted_scratch = quoted_scratch.clone();
        async move {
            editor
                .execute(&format!(
                    "INSERT INTO {quoted_scratch} (id, label) VALUES (1, 'initial')"
                ))
                .await
                .unwrap();

            editor.execute("BEGIN").await.unwrap();
            let create_temp = match store {
                Store::Postgres => format!("CREATE TEMP TABLE {quoted_temp} (n INT)"),
                Store::MariaDb => format!("CREATE TEMPORARY TABLE {quoted_temp} (n INT)"),
            };
            editor.execute(&create_temp).await.unwrap();
            editor
                .execute(&format!("INSERT INTO {quoted_temp} VALUES (42)"))
                .await
                .unwrap();
            let temp_rows = editor
                .execute(&format!("SELECT n FROM {quoted_temp}"))
                .await
                .unwrap();
            assert_eq!(first_text(&temp_rows), "42");

            editor
                .execute(&format!(
                    "UPDATE {quoted_scratch} SET label = 'uncommitted' WHERE id = 1"
                ))
                .await
                .unwrap();
            let editor_seen = editor
                .execute(&format!("SELECT label FROM {quoted_scratch} WHERE id = 1"))
                .await
                .unwrap();
            assert_eq!(first_text(&editor_seen), "uncommitted");

            let main_seen = main_driver
                .execute(&format!("SELECT label FROM {quoted_scratch} WHERE id = 1"))
                .await
                .unwrap();
            assert_eq!(first_text(&main_seen), "initial");

            let main_temp_err = main_driver
                .execute(&format!("SELECT n FROM {quoted_temp}"))
                .await
                .unwrap_err();
            assert!(
                matches!(main_temp_err, SqlError::Server(_)),
                "{main_temp_err:?}"
            );
            let main_ping = main_driver.execute("SELECT 1").await.unwrap();
            assert_eq!(first_text(&main_ping), "1");

            editor.execute("ROLLBACK").await.unwrap();

            let updated = editor
                .execute(&format!(
                    "UPDATE {quoted_scratch} SET label = 'updated' WHERE id = 1"
                ))
                .await
                .unwrap();
            assert_eq!(updated, [Outcome::Affected(1)]);

            let selected = editor
                .execute(&format!("SELECT label FROM {quoted_scratch} WHERE id = 1"))
                .await
                .unwrap();
            assert_eq!(first_text(&selected), "updated");

            let main_after = main_driver
                .execute(&format!("SELECT label FROM {quoted_scratch} WHERE id = 1"))
                .await
                .unwrap();
            assert_eq!(first_text(&main_after), "updated");
        }
    })
    .await;

    let _ = main_driver
        .execute(&format!("DROP TABLE IF EXISTS {quoted_scratch}"))
        .await;
    if let Err(err) = run {
        std::panic::resume_unwind(err.into_panic());
    }
}

async fn cancel_stops_editor_sleep_while_main_session_stays_responsive(store: Store) {
    if !live() {
        return;
    }

    let config = store.config();
    let password = Secret::new("krust-dev");
    let connected = connect(&config, Some(&password), None, None)
        .await
        .expect("connect main session");
    let Session::Sql(main_driver) = &connected.session else {
        panic!("expected a SQL session");
    };
    let query_session = connected
        .open_sql_driver(&config, Some(&password))
        .await
        .expect("open dedicated SQL editor session");
    let editor = query_session.driver();

    let started = Instant::now();
    let sleeper = tokio::spawn({
        let editor = editor.clone();
        let sleep_sql = store.sleep_sql();
        async move { editor.execute(sleep_sql).await }
    });

    tokio::time::sleep(Duration::from_millis(300)).await;

    let main_check = main_driver.execute("SELECT 1").await.unwrap();
    assert_eq!(first_text(&main_check), "1");

    editor.cancel().await.expect("send cancel");
    let result = sleeper.await.unwrap();
    assert_eq!(result, Err(SqlError::Canceled));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel took {:?}",
        started.elapsed()
    );

    let editor_check = editor.execute("SELECT 1").await.unwrap();
    assert_eq!(first_text(&editor_check), "1");
}

async fn schema_catalog_load_returns_type_matrix_and_drives_completions(store: Store) {
    if !live() {
        return;
    }

    let config = store.config();
    let password = Secret::new("krust-dev");
    let connected = connect(&config, Some(&password), None, None)
        .await
        .expect("connect main session");
    let Session::Sql(driver) = &connected.session else {
        panic!("expected a SQL session");
    };

    let catalog = SchemaCatalog::load(driver.as_ref())
        .await
        .expect("load schema catalog");

    let expected_schema = store.schema();
    assert!(
        catalog.schemas.iter().any(|s| s == expected_schema),
        "expected schema {expected_schema} in {:?}",
        catalog.schemas
    );
    if store == Store::Postgres {
        assert_eq!(catalog.schemas.first().map(String::as_str), Some("public"));
    }

    let tm = catalog
        .tables
        .iter()
        .find(|table| table.schema == expected_schema && table.name == "type_matrix")
        .expect("type_matrix should be in SchemaCatalog");
    assert_eq!(tm.kind, TableKind::Table);

    let (expected_cols, expected_id_type) = match store {
        Store::Postgres => (24, "integer"),
        Store::MariaDb => (25, "int(11)"),
    };
    assert_eq!(tm.columns.len(), expected_cols);

    let id_col = tm
        .columns
        .iter()
        .find(|col| col.column.name == "id")
        .expect("id column");
    assert_eq!(id_col.column.db_type, expected_id_type);
    assert!(!id_col.nullable);

    let text_col = tm
        .columns
        .iter()
        .find(|col| col.column.name == "c_text")
        .expect("c_text column");
    assert_eq!(text_col.column.db_type, "text");
    assert!(text_col.nullable);

    let sql = "SELECT tm. FROM type_matrix tm";
    let cursor = sql.find("tm.").unwrap() + 3;
    let completion = suggest(sql, cursor, store.dialect(), &catalog);
    let text_item = completion
        .items
        .iter()
        .find(|item| item.insert_text == "c_text")
        .expect("c_text completion candidate");
    assert_eq!(text_item.kind, CandidateKind::Column);
    assert_eq!(
        text_item.label,
        format!("{expected_schema}.type_matrix.c_text")
    );
    assert_eq!(text_item.detail, "text · nullable");

    let script = "SELECT 1;\nSELECT *\n  FROMM type_matrix";
    let spans = split_statements(script, store.dialect());
    let bad = &spans[1];
    let err = driver.execute(bad.sql).await.unwrap_err();
    let located = locate_error(script, bad.range.start, bad.sql, &err);
    let location = located.location.expect("resolved error location");
    assert_eq!(location.line, 3, "error: {located:?}");
}

async fn filtered_bulk_catalog_past_200_and_context_switching(store: Store) {
    if !live() {
        return;
    }
    let (admin_cfg, admin_pw) = store.admin_sql_config();
    let driver: Arc<dyn SqlDriver> = match store {
        Store::Postgres => Arc::new(
            PgDriver::connect(&admin_cfg, Some(&admin_pw))
                .await
                .unwrap(),
        ),
        Store::MariaDb => Arc::new(
            MariaDbDriver::connect(&admin_cfg, Some(&admin_pw))
                .await
                .unwrap(),
        ),
    };
    let dialect = store.dialect();
    let s1 = scratch_name("f8_shown");
    let s2 = scratch_name("f8_hidden");
    let q1 = dialect.quote_ident(&s1);
    let q2 = dialect.quote_ident(&s2);

    let create_ns = |q: &str| match store {
        Store::Postgres => format!("CREATE SCHEMA {q}"),
        Store::MariaDb => format!("CREATE DATABASE {q}"),
    };
    driver.execute(&create_ns(&q1)).await.unwrap();
    driver.execute(&create_ns(&q2)).await.unwrap();

    let result = tokio::spawn({
        let driver = driver.clone();
        let s1 = s1.clone();
        let s2 = s2.clone();
        let q1 = q1.clone();
        let q2 = q2.clone();
        async move {
            // Seed 204 alphabetically earlier tables (`a001`..`a204`) plus
            // `tasklist` (table #205) so any 200-table cap loses `tasklist`.
            for i in 1..=204 {
                let tbl = format!("{q1}.a{i:03}");
                driver
                    .execute(&format!("CREATE TABLE {tbl} (id INT PRIMARY KEY)"))
                    .await
                    .unwrap();
            }
            driver
                .execute(&format!(
                    "CREATE TABLE {q1}.tasklist (id INT PRIMARY KEY, title VARCHAR(32))"
                ))
                .await
                .unwrap();
            driver
                .execute(&format!("INSERT INTO {q1}.tasklist VALUES (7, 'ship f8')"))
                .await
                .unwrap();
            driver
                .execute(&format!(
                    "CREATE TABLE {q2}.hidden_tbl (id INT PRIMARY KEY)"
                ))
                .await
                .unwrap();

            assert!(driver.databases().await.unwrap().iter().any(|d| d
                == match store {
                    Store::Postgres => "krust",
                    Store::MariaDb => s1.as_str(),
                }));
            if store == Store::MariaDb {
                assert_eq!(driver.current_database().await.unwrap(), None);
            } else {
                assert_eq!(
                    driver.current_database().await.unwrap().as_deref(),
                    Some("krust")
                );
            }

            let allowed = BTreeSet::from([s1.clone()]);
            let catalog = SchemaCatalog::load_filtered(driver.as_ref(), Some(&allowed), Some(&s1))
                .await
                .unwrap();
            assert_eq!(catalog.schemas, vec![s1.clone()]);
            assert!(
                !catalog
                    .tables
                    .iter()
                    .any(|t| t.schema == s2 || t.name == "hidden_tbl"),
                "hidden schema must stay out of filtered catalog"
            );
            let tasklist = catalog
                .tables
                .iter()
                .find(|t| t.schema == s1 && t.name == "tasklist")
                .expect("tasklist present beyond table #200");
            assert!(
                tasklist.columns.iter().any(|c| c.column.name == "id"),
                "tasklist id column must load beyond 200 tables"
            );
            assert!(
                tasklist.columns.iter().any(|c| c.column.name == "title"),
                "tasklist title column must load beyond 200 tables"
            );

            let comp = suggest("SELECT tl. FROM tasklist tl", 10, dialect, &catalog);
            assert!(comp.items.iter().any(|c| c.insert_text == "title"));

            driver.use_schema(&s1).await.unwrap();
            if store == Store::MariaDb {
                assert_eq!(
                    driver.current_database().await.unwrap().as_deref(),
                    Some(s1.as_str())
                );
            }
            let rows = driver
                .execute("SELECT title FROM tasklist WHERE id = 7")
                .await
                .unwrap();
            assert_eq!(first_text(&rows), "ship f8");
        }
    })
    .await;

    let drop_ns = |q: &str| match store {
        Store::Postgres => format!("DROP SCHEMA IF EXISTS {q} CASCADE"),
        Store::MariaDb => format!("DROP DATABASE IF EXISTS {q}"),
    };
    let _ = driver.execute(&drop_ns(&q1)).await;
    let _ = driver.execute(&drop_ns(&q2)).await;

    if let Err(err) = result {
        std::panic::resume_unwind(err.into_panic());
    }
}

mod postgres {
    use super::*;

    #[tokio::test]
    async fn query_session_isolation_and_dml() {
        query_session_isolates_transactions_and_runs_select_and_update(Store::Postgres).await;
    }

    #[tokio::test]
    async fn query_session_cancel_keeps_main_responsive() {
        cancel_stops_editor_sleep_while_main_session_stays_responsive(Store::Postgres).await;
    }

    #[tokio::test]
    async fn schema_catalog_and_completions() {
        schema_catalog_load_returns_type_matrix_and_drives_completions(Store::Postgres).await;
    }

    #[tokio::test]
    async fn filtered_bulk_catalog_past_200_and_use_schema() {
        filtered_bulk_catalog_past_200_and_context_switching(Store::Postgres).await;
    }
}

mod mariadb {
    use super::*;

    #[tokio::test]
    async fn query_session_isolation_and_dml() {
        query_session_isolates_transactions_and_runs_select_and_update(Store::MariaDb).await;
    }

    #[tokio::test]
    async fn query_session_cancel_keeps_main_responsive() {
        cancel_stops_editor_sleep_while_main_session_stays_responsive(Store::MariaDb).await;
    }

    #[tokio::test]
    async fn schema_catalog_and_completions() {
        schema_catalog_load_returns_type_matrix_and_drives_completions(Store::MariaDb).await;
    }

    #[tokio::test]
    async fn filtered_bulk_catalog_past_200_and_use_schema() {
        filtered_bulk_catalog_past_200_and_context_switching(Store::MariaDb).await;
    }
}
