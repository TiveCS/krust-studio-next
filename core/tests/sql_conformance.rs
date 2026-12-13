//! The SQL driver conformance suite, against the stores in `dev/compose.yaml`.
//!
//! The live tests run when `KRUST_LIVE=1`. Without it they print "skipped"
//! and pass, so `cargo test` works without the stack. The `check_*` functions
//! take any [`SqlDriver`], so each driver runs the same checks.

use std::{
    env,
    sync::Arc,
    time::{Duration, Instant},
};

use krust_core::{
    model::{
        Cell, Column, ColumnKind, Direction, Filter, Op, ResultSet, RowChange, RowKey, Secret,
        Sort, SqlConfig, TlsMode, Value,
    },
    sql::{
        Browse, Dialect, IndexInfo, Outcome, SqlDriver, SqlError, TableInfo, TableKind, TableRef,
        browse::{PAGE_ROWS, Query, search_filter},
        postgres::PgDriver,
    },
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

fn postgres_config(tls: TlsMode) -> SqlConfig {
    SqlConfig {
        host: "127.0.0.1".into(),
        port: 15432,
        user: "krust".into(),
        database: Some("krust".into()),
        tls,
        ssh: None,
    }
}

async fn postgres_with(tls: TlsMode) -> PgDriver {
    let driver = PgDriver::connect(&postgres_config(tls), Some(&Secret::new("krust-dev")))
        .await
        .expect("connect to the dev Postgres");
    // timestamptz prints in the session time zone.
    assert_eq!(
        driver.execute("SET TimeZone = 'UTC'").await.unwrap(),
        [Outcome::Affected(0)]
    );
    driver
}

async fn postgres() -> Option<PgDriver> {
    if !live() {
        return None;
    }
    Some(postgres_with(TlsMode::Disable).await)
}

/// Each cell as text, with bytes as `\x` and hex digits, the way Postgres
/// prints `bytea`.
fn texts(row: &[Cell]) -> Vec<Option<String>> {
    row.iter()
        .map(|cell| match cell {
            Cell::Null => None,
            Cell::Text(text) => Some(text.clone()),
            Cell::Bytes { len, preview } => {
                assert_eq!(*len, preview.len() as u64, "a short value fits the preview");
                Some(preview.iter().fold(r"\x".to_string(), |mut hex, byte| {
                    hex.push_str(&format!("{byte:02x}"));
                    hex
                }))
            }
        })
        .collect()
}

fn single_rows(outcomes: Vec<Outcome>) -> ResultSet {
    match <[Outcome; 1]>::try_from(outcomes) {
        Ok([Outcome::Rows(set)]) => set,
        other => panic!("expected one result set, got {other:?}"),
    }
}

/// The first column of every row.
fn firsts(set: &ResultSet) -> Vec<String> {
    set.rows()
        .map(|row| match &row[0] {
            Cell::Text(text) => text.clone(),
            other => panic!("expected text, got {other:?}"),
        })
        .collect()
}

fn cond(column: &str, op: Op) -> Filter {
    Filter::Cond {
        column: column.into(),
        op,
    }
}

fn by_id() -> Vec<Sort> {
    vec![Sort {
        column: "id".into(),
        direction: Direction::Asc,
    }]
}

/// One `type_matrix` column: name, catalog type, prepared-statement type,
/// kind, and the server's text for rows 1, 2, and 3.
struct Expected {
    name: &'static str,
    catalog_type: &'static str,
    statement_type: &'static str,
    kind: ColumnKind,
    values: [Option<&'static str>; 3],
}

const fn col(
    name: &'static str,
    catalog_type: &'static str,
    statement_type: &'static str,
    kind: ColumnKind,
    values: [Option<&'static str>; 3],
) -> Expected {
    Expected {
        name,
        catalog_type,
        statement_type,
        kind,
        values,
    }
}

/// The values from `dev/seed/postgres/01_type_matrix.sql` as `psql` prints
/// them with `TimeZone` set to UTC. Postgres rewrites some literals: the
/// interval `-3 years 2 mons` and the `timestamptz` offsets, and `char(8)`
/// pads with spaces.
#[rustfmt::skip]
const POSTGRES_TYPE_MATRIX: [Expected; 24] = {
    use ColumnKind::*;
    [
        col("id", "integer", "int4", Integer, [Some("1"), Some("2"), Some("3")]),
        col("c_bool", "boolean", "bool", Bool, [Some("t"), Some("f"), None]),
        col("c_smallint", "smallint", "int2", Integer, [Some("12"), Some("-32768"), None]),
        col("c_integer", "integer", "int4", Integer, [Some("42"), Some("2147483647"), None]),
        col("c_bigint", "bigint", "int8", Integer, [Some("1234567890123"), Some("9223372036854775807"), None]),
        col("c_numeric", "numeric(38,10)", "numeric", Decimal, [Some("12345.6789000000"), Some("9999999999999999999999999999.9999999999"), None]),
        col("c_real", "real", "float4", Float, [Some("3.25"), Some("-1.5e-30"), None]),
        col("c_double", "double precision", "float8", Float, [Some("2.718281828459045"), Some("1.7976931348623157e+308"), None]),
        col("c_text", "text", "text", Text, [Some("plain text"), Some("NULL"), None]),
        col("c_varchar", "character varying(64)", "varchar", Text, [Some("varchar value"), Some(""), None]),
        col("c_char", "character(8)", "bpchar", Text, [Some("char    "), Some("x       "), None]),
        col("c_date", "date", "date", Temporal, [Some("2026-12-12"), Some("0001-01-01"), None]),
        col("c_time", "time without time zone", "time", Temporal, [Some("08:30:00"), Some("23:59:59.999999"), None]),
        col("c_timetz", "time with time zone", "timetz", Temporal, [Some("08:30:00+07"), Some("23:59:59.999999-12"), None]),
        col("c_timestamp", "timestamp without time zone", "timestamp", Temporal, [Some("2026-12-12 08:30:00"), Some("1999-12-31 23:59:59.999999"), None]),
        col("c_timestamptz", "timestamp with time zone", "timestamptz", Temporal, [Some("2026-12-12 01:30:00+00"), Some("1970-01-01 00:00:00+00"), None]),
        col("c_interval", "interval", "interval", Temporal, [Some("1 day 02:03:04"), Some("-2 years -10 mons"), None]),
        col("c_uuid", "uuid", "uuid", Uuid, [Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"), Some("00000000-0000-0000-0000-000000000000"), None]),
        col("c_json", "json", "json", Json, [Some(r#"{"name": "krust", "tags": ["a", "b"]}"#), Some(r#"{"emoji": "🦀", "quote": "a \"b\" c", "nested": {"n": null}}"#), None]),
        col("c_jsonb", "jsonb", "jsonb", Json, [Some(r#"{"name": "krust", "tags": ["a", "b"]}"#), Some(r#"{"emoji": "🦀", "quote": "a \"b\" c", "nested": {"n": null}}"#), None]),
        col("c_bytea", "bytea", "bytea", Binary, [Some(r"\xdeadbeef"), Some(r"\x00ff00"), None]),
        col("c_inet", "inet", "inet", Other, [Some("192.168.1.10"), Some("2001:db8::1"), None]),
        col("c_int_array", "integer[]", "int4[]", Array, [Some("{1,2,3}"), Some("{}"), None]),
        col("c_text_array", "text[]", "text[]", Array, [Some(r#"{alpha,"beta gamma"}"#), Some(r#"{NULL,"","comma, inside"}"#), None]),
    ]
};

fn expected_rows(expected: &[Expected]) -> Vec<Vec<Option<String>>> {
    (0..3)
        .map(|row| {
            expected
                .iter()
                .map(|column| column.values[row].map(str::to_owned))
                .collect()
        })
        .collect()
}

/// Reads `type_matrix` through `execute` and through `browse`. Both must
/// return the server's text for every value, and agree on column kinds.
async fn check_type_matrix(db: &dyn SqlDriver, table: &TableRef, expected: &[Expected]) {
    let set = single_rows(
        db.execute(&format!(
            "SELECT * FROM {} ORDER BY id",
            db.dialect().quote_table(table)
        ))
        .await
        .unwrap(),
    );
    let statement_columns: Vec<_> = expected
        .iter()
        .map(|column| Column {
            name: column.name.into(),
            db_type: column.statement_type.into(),
            kind: column.kind,
        })
        .collect();
    assert_eq!(set.columns(), statement_columns);
    assert_eq!(
        set.rows().map(texts).collect::<Vec<_>>(),
        expected_rows(expected)
    );

    let details = db.describe(table).await.unwrap();
    let catalog_columns: Vec<_> = expected
        .iter()
        .map(|column| Column {
            name: column.name.into(),
            db_type: column.catalog_type.into(),
            kind: column.kind,
        })
        .collect();
    let described: Vec<_> = details
        .columns
        .iter()
        .map(|info| info.column.clone())
        .collect();
    assert_eq!(described, catalog_columns);
    assert_eq!(details.primary_key, ["id"]);

    let page = db
        .browse(&Browse {
            table: table.clone(),
            columns: described.clone(),
            filter: None,
            sort: by_id(),
            limit: 10,
            offset: 0,
        })
        .await
        .unwrap();
    assert_eq!(page.columns(), described);
    assert_eq!(
        page.rows().map(texts).collect::<Vec<_>>(),
        expected_rows(expected)
    );
}

/// Filters, sort, and paging on `type_matrix`, which has `id`, `c_text`, and
/// `c_bigint` on every store.
async fn check_browse(db: &dyn SqlDriver, table: &TableRef) {
    let columns: Vec<_> = db
        .describe(table)
        .await
        .unwrap()
        .columns
        .into_iter()
        .map(|info| info.column)
        .collect();
    let ids = async |filter: Option<Filter>, sort: Vec<Sort>, limit: u32, offset: u64| {
        let page = db
            .browse(&Browse {
                table: table.clone(),
                columns: columns.clone(),
                filter,
                sort,
                limit,
                offset,
            })
            .await?;
        Ok::<_, SqlError>(firsts(&page))
    };
    let injection = "'; DROP TABLE type_matrix; --";
    let cases = [
        (cond("c_text", Op::Eq("NULL".into())), vec!["2"]),
        (cond("c_text", Op::IsNull), vec!["3"]),
        (cond("c_text", Op::IsNotNull), vec!["1", "2"]),
        (cond("c_text", Op::Ne("NULL".into())), vec!["1"]),
        (cond("c_bigint", Op::Gt("1234567890123".into())), vec!["2"]),
        (cond("c_bigint", Op::Le("1234567890123".into())), vec!["1"]),
        (
            cond("c_bigint", Op::In(vec!["1".into(), "1234567890123".into()])),
            vec!["1"],
        ),
        (cond("c_bigint", Op::In(Vec::new())), vec![]),
        (cond("c_text", Op::Contains("AIN T".into())), vec!["1"]),
        (cond("c_text", Op::StartsWith("nu".into())), vec!["2"]),
        (cond("c_text", Op::EndsWith("TEXT".into())), vec!["1"]),
        // Wildcards in a value match only themselves.
        (cond("c_text", Op::Contains("_".into())), vec![]),
        (cond("c_text", Op::Contains("%".into())), vec![]),
        (cond("c_text", Op::Eq(injection.into())), vec![]),
        (cond("c_text", Op::Contains(injection.into())), vec![]),
        (
            Filter::Or(vec![
                cond("c_text", Op::IsNull),
                Filter::And(vec![
                    cond("c_bigint", Op::Gt("0".into())),
                    cond("c_text", Op::Contains("plain".into())),
                ]),
            ]),
            vec!["1", "3"],
        ),
    ];
    for (filter, expected) in cases {
        let found = ids(Some(filter.clone()), by_id(), 10, 0).await.unwrap();
        assert_eq!(found, expected, "{filter:?}");
    }

    let desc = vec![Sort {
        column: "id".into(),
        direction: Direction::Desc,
    }];
    assert_eq!(ids(None, desc, 10, 0).await.unwrap(), ["3", "2", "1"]);
    assert_eq!(ids(None, by_id(), 1, 1).await.unwrap(), ["2"]);
    assert_eq!(ids(None, by_id(), 10, 0).await.unwrap(), ["1", "2", "3"]);

    // The database casts each value to the column type, and rejects text
    // that does not parse.
    let error = ids(Some(cond("c_bigint", Op::Eq("abc".into()))), by_id(), 10, 0)
        .await
        .unwrap_err();
    assert!(matches!(error, SqlError::Server(_)), "{error:?}");
}

/// Exact counts and planner estimates, with and without a filter.
async fn check_count(db: &dyn SqlDriver, type_matrix: &TableRef, big_table: &TableRef) {
    let text_null = cond("c_text", Op::IsNull);
    assert_eq!(db.count(type_matrix, None).await.unwrap(), 3);
    assert_eq!(db.count(type_matrix, Some(&text_null)).await.unwrap(), 1);
    let paid = cond("status", Op::Eq("paid".into()));
    assert_eq!(db.count(big_table, Some(&paid)).await.unwrap(), 250_000);

    // The planner's guess is near the truth on an analyzed table.
    let estimate = db.estimate(big_table, None).await.unwrap();
    assert!(
        (900_000..=1_100_000).contains(&estimate),
        "estimate {estimate}"
    );
    let estimate = db.estimate(big_table, Some(&paid)).await.unwrap();
    assert!(
        (200_000..=300_000).contains(&estimate),
        "estimate {estimate}"
    );
    // It is a guess on a table that was never analyzed, but never zero.
    assert!(db.estimate(type_matrix, None).await.unwrap() > 0);

    // A value the column type cannot parse is the server's error.
    let bad = cond("c_bigint", Op::Eq("abc".into()));
    for error in [
        db.count(type_matrix, Some(&bad)).await.unwrap_err(),
        db.estimate(type_matrix, Some(&bad)).await.unwrap_err(),
    ] {
        assert!(matches!(error, SqlError::Server(_)), "{error:?}");
    }
}

#[tokio::test]
async fn postgres_type_matrix_reads_back_as_server_text() {
    let Some(db) = postgres().await else { return };
    check_type_matrix(
        &db,
        &TableRef::new("public", "type_matrix"),
        &POSTGRES_TYPE_MATRIX,
    )
    .await;
}

#[tokio::test]
async fn postgres_browse_filters_sorts_and_pages() {
    let Some(db) = postgres().await else { return };
    check_browse(&db, &TableRef::new("public", "type_matrix")).await;
}

#[tokio::test]
async fn postgres_counts_and_estimates_rows() {
    let Some(db) = postgres().await else { return };
    check_count(
        &db,
        &TableRef::new("public", "type_matrix"),
        &TableRef::new("public", "big_table"),
    )
    .await;
}

#[tokio::test]
async fn postgres_catalog_lists_and_describes_objects() {
    let Some(db) = postgres().await else { return };
    // DDL in Postgres is transactional, so the rollback leaves no trace.
    db.execute("BEGIN").await.unwrap();
    let outcomes = db
        .execute(
            "CREATE SCHEMA krust_conformance;
             CREATE TABLE krust_conformance.orders (
                 id bigint,
                 line integer,
                 status text NOT NULL DEFAULT 'new',
                 total numeric(12, 2),
                 PRIMARY KEY (line, id)
             );
             COMMENT ON COLUMN krust_conformance.orders.status IS 'Where the order is';
             CREATE UNIQUE INDEX orders_lower_status ON krust_conformance.orders (lower(status), total);
             CREATE VIEW krust_conformance.open_orders AS SELECT * FROM krust_conformance.orders;
             CREATE MATERIALIZED VIEW krust_conformance.order_totals AS SELECT sum(total) FROM krust_conformance.orders;",
        )
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 6);

    let schemas = db.schemas().await.unwrap();
    assert!(schemas.contains(&"public".to_string()), "{schemas:?}");
    assert!(
        schemas.contains(&"krust_conformance".to_string()),
        "{schemas:?}"
    );
    assert!(
        !schemas
            .iter()
            .any(|schema| schema.starts_with("pg_") || schema == "information_schema")
    );

    let table = |name: &str, kind| TableInfo {
        name: name.into(),
        kind,
    };
    assert_eq!(
        db.tables("krust_conformance").await.unwrap(),
        [
            table("open_orders", TableKind::View),
            table("order_totals", TableKind::MaterializedView),
            table("orders", TableKind::Table),
        ]
    );

    let orders = db
        .describe(&TableRef::new("krust_conformance", "orders"))
        .await
        .unwrap();
    let summary: Vec<_> = orders
        .columns
        .iter()
        .map(|info| {
            (
                info.column.name.as_str(),
                info.column.db_type.as_str(),
                info.nullable,
                info.default.as_deref(),
                info.comment.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("id", "bigint", false, None, None),
            ("line", "integer", false, None, None),
            (
                "status",
                "text",
                false,
                Some("'new'::text"),
                Some("Where the order is")
            ),
            ("total", "numeric(12,2)", true, None, None),
        ]
    );
    assert_eq!(orders.primary_key, ["line", "id"]);
    assert_eq!(
        orders.indexes,
        [
            IndexInfo {
                name: "orders_lower_status".into(),
                columns: vec!["lower(status)".into(), "total".into()],
                unique: true,
                primary: false,
            },
            IndexInfo {
                name: "orders_pkey".into(),
                columns: vec!["line".into(), "id".into()],
                unique: true,
                primary: true,
            },
        ]
    );

    let view = db
        .describe(&TableRef::new("krust_conformance", "open_orders"))
        .await
        .unwrap();
    assert_eq!(view.columns.len(), 4);
    assert_eq!(view.primary_key, Vec::<String>::new());
    assert_eq!(view.estimated_rows, None);

    let missing = db
        .describe(&TableRef::new("public", "no_such_table"))
        .await
        .unwrap();
    assert!(missing.columns.is_empty());
    db.execute("ROLLBACK").await.unwrap();

    let big = db
        .describe(&TableRef::new("public", "big_table"))
        .await
        .unwrap();
    let estimate = big.estimated_rows.expect("big_table is analyzed");
    assert!((900_000..=1_100_000).contains(&estimate), "{estimate}");
}

#[tokio::test]
async fn postgres_execute_returns_one_outcome_per_statement() {
    let Some(db) = postgres().await else { return };
    let outcomes = db
        .execute(
            "CREATE TEMP TABLE script_rows (n int);
             INSERT INTO script_rows VALUES (1), (2);
             SELECT n FROM script_rows ORDER BY n;
             DROP TABLE script_rows;",
        )
        .await
        .unwrap();
    let [first, second, Outcome::Rows(set), last] = <[Outcome; 4]>::try_from(outcomes).unwrap()
    else {
        panic!("the third statement returns rows");
    };
    assert_eq!(
        [first, second, last],
        [
            Outcome::Affected(0),
            Outcome::Affected(2),
            Outcome::Affected(0)
        ]
    );
    // A script skips the prepare step, so its columns have no type.
    assert_eq!(
        set.columns(),
        [Column {
            name: "n".into(),
            db_type: String::new(),
            kind: ColumnKind::Other,
        }]
    );
    assert_eq!(firsts(&set), ["1", "2"]);

    let empty = single_rows(db.execute("SELECT 1 AS one WHERE false").await.unwrap());
    assert!(empty.is_empty());
    assert_eq!(empty.columns()[0].kind, ColumnKind::Integer);

    let SqlError::Server(error) = db
        .execute("SELECT nope FROM type_matrix")
        .await
        .unwrap_err()
    else {
        panic!("expected a server error");
    };
    assert_eq!((error.code.as_str(), error.position), ("42703", Some(8)));

    // A bad statement inside a transaction reports its own error, not
    // "current transaction is aborted".
    db.execute("BEGIN").await.unwrap();
    let SqlError::Server(error) = db.execute("SELECT nope").await.unwrap_err() else {
        panic!("expected a server error");
    };
    assert_eq!(error.code, "42703");
    db.execute("ROLLBACK").await.unwrap();
}

#[tokio::test]
async fn postgres_apply_writes_a_change_set_in_one_transaction() {
    let Some(db) = postgres().await else { return };
    let quote = |name: &str| Dialect::Postgres.quote_ident(name);
    let (table_name, name_column) = (r#"we"ird; DROP TABLE type_matrix; --"#, r#"na"me"#);
    db.execute(&format!(
        "CREATE TEMP TABLE {} (id int PRIMARY KEY, {} text, note text DEFAULT 'none')",
        quote(table_name),
        quote(name_column)
    ))
    .await
    .unwrap();
    let temp_schema = single_rows(
        db.execute("SELECT nspname::text FROM pg_namespace WHERE oid = pg_my_temp_schema()")
            .await
            .unwrap(),
    );
    let table = TableRef::new(firsts(&temp_schema).remove(0), table_name);
    let details = db.describe(&table).await.unwrap();
    assert_eq!(details.primary_key, ["id"]);
    let read_all = async || {
        let page = db
            .browse(&Browse {
                table: table.clone(),
                columns: details
                    .columns
                    .iter()
                    .map(|info| info.column.clone())
                    .collect(),
                filter: None,
                sort: by_id(),
                limit: 100,
                offset: 0,
            })
            .await
            .unwrap();
        page.rows().map(texts).collect::<Vec<_>>()
    };
    let key = |id: &str| RowKey::new(vec![("id".into(), id.into())]).unwrap();
    let text = |value: &str| Value::Text(value.into());
    let row = |values: [Option<&str>; 3]| values.map(|value| value.map(str::to_owned)).to_vec();

    let changes = [
        RowChange::Insert {
            values: vec![
                ("id".into(), text("1")),
                (name_column.into(), text("O'Brien")),
            ],
        },
        RowChange::Insert {
            values: vec![
                ("id".into(), text("2")),
                (name_column.into(), text("")),
                ("note".into(), Value::Null),
            ],
        },
        RowChange::Insert {
            values: vec![("id".into(), text("3"))],
        },
        RowChange::Update {
            key: key("1"),
            changes: vec![("note".into(), text("x'; DROP TABLE type_matrix; --"))],
        },
    ];
    let statements = Dialect::Postgres.changes(&table, &changes);
    assert_eq!(db.apply(&statements).await.unwrap(), [1, 1, 1, 1]);
    assert_eq!(
        read_all().await,
        [
            row([
                Some("1"),
                Some("O'Brien"),
                Some("x'; DROP TABLE type_matrix; --")
            ]),
            row([Some("2"), Some(""), None]),
            row([Some("3"), None, Some("none")]),
        ]
    );

    let deletes = Dialect::Postgres.changes(
        &table,
        &[
            RowChange::Delete { key: key("2") },
            RowChange::Delete { key: key("404") },
        ],
    );
    assert_eq!(db.apply(&deletes).await.unwrap(), [1, 0]);

    // The second insert breaks the primary key, so the first one rolls back.
    let failing = Dialect::Postgres.changes(
        &table,
        &[
            RowChange::Insert {
                values: vec![("id".into(), text("4"))],
            },
            RowChange::Insert {
                values: vec![("id".into(), text("1"))],
            },
        ],
    );
    let SqlError::Server(error) = db.apply(&failing).await.unwrap_err() else {
        panic!("expected a server error");
    };
    assert_eq!(error.code, "23505");
    assert_eq!(
        read_all().await,
        [
            row([
                Some("1"),
                Some("O'Brien"),
                Some("x'; DROP TABLE type_matrix; --")
            ]),
            row([Some("3"), None, Some("none")]),
        ]
    );

    let type_matrix = single_rows(
        db.execute("SELECT count(*) FROM type_matrix")
            .await
            .unwrap(),
    );
    assert_eq!(firsts(&type_matrix), ["3"]);
}

#[tokio::test]
async fn postgres_cancel_stops_a_running_statement() {
    let Some(db) = postgres().await else { return };
    let db = Arc::new(db);
    let started = Instant::now();
    let sleeper = tokio::spawn({
        let db = db.clone();
        async move { db.execute("SELECT pg_sleep(30)").await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    db.cancel().await.unwrap();
    let result = sleeper.await.unwrap();
    assert_eq!(result, Err(SqlError::Canceled));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // The session still works after the cancel.
    let set = single_rows(db.execute("SELECT 1").await.unwrap());
    assert_eq!(firsts(&set), ["1"]);
}

#[tokio::test]
async fn postgres_tls_modes_reach_the_server() {
    if !live() {
        return;
    }
    for (mode, encrypted) in [
        (TlsMode::Disable, "f"),
        (TlsMode::Prefer, "t"),
        (TlsMode::Require, "t"),
    ] {
        let db = postgres_with(mode).await;
        let set = single_rows(
            db.execute("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
                .await
                .unwrap(),
        );
        assert_eq!(firsts(&set), [encrypted], "{mode:?}");
    }
}

#[tokio::test]
async fn postgres_wrong_password_is_a_server_error() {
    if !live() {
        return;
    }
    let error = PgDriver::connect(
        &postgres_config(TlsMode::Disable),
        Some(&Secret::new("wrong")),
    )
    .await
    .err()
    .expect("the login fails");
    let SqlError::Server(error) = error else {
        panic!("expected a server error, got {error:?}");
    };
    assert_eq!(error.code, "28P01");
}

/// Median, min, and max of `runs`, for the perf report.
fn spread(mut runs: Vec<Duration>) -> String {
    runs.sort();
    format!(
        "median {:?} (min {:?}, max {:?})",
        runs[runs.len() / 2],
        runs[0],
        runs[runs.len() - 1]
    )
}

/// Time to the first page of `big_table`: what the table browser does when a
/// table opens. Run with `--release --nocapture` to read the numbers.
#[tokio::test]
async fn postgres_first_page_of_big_table() {
    let Some(db) = postgres().await else { return };
    let table = TableRef::new("public", "big_table");
    const RUNS: usize = 21;
    let mut round_trips = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        single_rows(db.execute("SELECT 1").await.unwrap());
        round_trips.push(started.elapsed());
    }
    eprintln!(
        "SELECT 1 through execute, {RUNS} runs: {}",
        spread(round_trips)
    );

    for offset in [0, 900_000] {
        let (mut describes, mut browses, mut totals) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..RUNS {
            let started = Instant::now();
            let details = db.describe(&table).await.unwrap();
            let described = Instant::now();
            let set = db
                .browse(&Browse {
                    table: table.clone(),
                    columns: details
                        .columns
                        .into_iter()
                        .map(|info| info.column)
                        .collect(),
                    filter: None,
                    sort: by_id(),
                    limit: 500,
                    offset,
                })
                .await
                .unwrap();
            let done = Instant::now();
            assert_eq!(set.len(), 500);
            assert_eq!(set.row(0)[0], Cell::Text((offset + 1).to_string()));
            assert_eq!(set.row(499)[0], Cell::Text((offset + 500).to_string()));
            describes.push(described - started);
            browses.push(done - described);
            totals.push(done - started);
        }
        eprintln!(
            "big_table OFFSET {offset} LIMIT 500, {RUNS} runs: describe + browse {}; describe {}; browse {}",
            spread(totals),
            spread(describes),
            spread(browses)
        );
    }
}

/// Time of each read the table browser makes on `big_table`: pages along a
/// scroll, in key order, sorted, filtered and searched, and the row counts.
/// Run with `--release --nocapture` to read the numbers.
#[tokio::test]
async fn postgres_table_browser_reads_of_big_table() {
    let Some(db) = postgres().await else { return };
    let table = TableRef::new("public", "big_table");
    let details = db.describe(&table).await.unwrap();
    let columns: Vec<Column> = details
        .columns
        .into_iter()
        .map(|info| info.column)
        .collect();
    const RUNS: usize = 11;

    let by_key = Query::default();
    let by_total = Query {
        filter: None,
        sort: Some(Sort {
            column: "total".into(),
            direction: Direction::Desc,
        }),
    };
    let paid = Query {
        filter: Some(cond("status", Op::Eq("paid".into()))),
        sort: None,
    };
    let searched = Query {
        filter: search_filter(&columns, "user99999@"),
        sort: None,
    };
    for (name, query, rows) in [
        (
            "key order",
            &by_key,
            [0, 100_000, 500_000, 900_000].as_slice(),
        ),
        ("sorted by total desc", &by_total, &[0, 100_000, 900_000]),
        ("status = paid", &paid, &[0, 200_000]),
        ("search user99999@", &searched, &[0]),
    ] {
        for &row in rows {
            let page = row / PAGE_ROWS;
            let read = query.page(&table, &columns, &details.primary_key, page);
            let mut runs = Vec::new();
            for _ in 0..RUNS {
                let started = Instant::now();
                let set = db.browse(&read).await.unwrap();
                runs.push(started.elapsed());
                assert!(set.len() <= PAGE_ROWS as usize);
            }
            eprintln!("page at row {row}, {name}, {RUNS} runs: {}", spread(runs));
        }
    }

    for (name, filter) in [("no filter", None), ("status = paid", paid.filter.as_ref())] {
        let (mut estimates, mut counts) = (Vec::new(), Vec::new());
        for _ in 0..RUNS {
            let started = Instant::now();
            db.estimate(&table, filter).await.unwrap();
            estimates.push(started.elapsed());
            let started = Instant::now();
            db.count(&table, filter).await.unwrap();
            counts.push(started.elapsed());
        }
        eprintln!(
            "{name}, {RUNS} runs: estimate {}; exact count {}",
            spread(estimates),
            spread(counts)
        );
    }
}
