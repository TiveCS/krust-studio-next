//! The SQL driver conformance suite, against the stores in `dev/compose.yaml`.
//!
//! Every check here runs once per store: the `postgres` and `mariadb` modules
//! at the end hold one test for each check. Where the databases differ, such
//! as the text a type prints or an error code, [`Store`] holds each store's
//! answer.
//!
//! The live tests run when `KRUST_LIVE=1`. Without it they print "skipped"
//! and pass, so `cargo test` works without the stack.

use std::{
    env,
    ops::RangeInclusive,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use krust_core::{
    model::{
        BYTES_PREVIEW_LEN, Cell, Column, ColumnKind, Direction, Filter, Op, ResultSet, RowChange,
        RowKey, Secret, Sort, SqlConfig, TlsMode, Value,
    },
    sql::{
        Browse, ColumnDefault, ColumnInfo, ForeignKey, ForeignKeyColumn, IndexInfo, KeyOptions,
        Outcome, ReferencingKey, ReferentialAction, SqlDriver, SqlError, TableInfo, TableKind,
        TableRef,
        browse::{
            Anchor, PAGE_ROWS, PageCache, Query, REFERENCED_PAGE_ROWS, ReferencedRows, Rows,
            RowsError, search_filter,
        },
        edit::Edits,
        mariadb::MariaDbDriver,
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

/// A store in `dev/compose.yaml`, and what differs between the stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Store {
    Postgres,
    MariaDb,
}

impl Store {
    fn config(self, tls: TlsMode) -> SqlConfig {
        SqlConfig {
            host: "127.0.0.1".into(),
            port: match self {
                Self::Postgres => 15432,
                Self::MariaDb => 13306,
            },
            user: "krust".into(),
            database: Some("krust".into()),
            tls,
            ca_file: None,
            ssh: None,
            shown_schemas: None,
        }
    }

    async fn try_connect(
        self,
        tls: TlsMode,
        password: &str,
    ) -> Result<Arc<dyn SqlDriver>, SqlError> {
        self.connect_config(&self.config(tls), password).await
    }

    async fn connect_config(
        self,
        config: &SqlConfig,
        password: &str,
    ) -> Result<Arc<dyn SqlDriver>, SqlError> {
        let password = Secret::new(password);
        let db: Arc<dyn SqlDriver> = match self {
            Self::Postgres => Arc::new(PgDriver::connect(config, Some(&password)).await?),
            Self::MariaDb => Arc::new(MariaDbDriver::connect(config, Some(&password)).await?),
        };
        Ok(db)
    }

    /// A session with times printed in UTC, as the expected values are.
    async fn connect_with(self, tls: TlsMode) -> Arc<dyn SqlDriver> {
        let db = self
            .try_connect(tls, "krust-dev")
            .await
            .unwrap_or_else(|error| panic!("connect to the dev {self:?}: {error}"));
        let utc = match self {
            Self::Postgres => "SET TimeZone = 'UTC'",
            Self::MariaDb => "SET time_zone = '+00:00'",
        };
        assert_eq!(db.execute(utc).await.unwrap(), [Outcome::Affected(0)]);
        db
    }

    async fn connect(self) -> Option<Arc<dyn SqlDriver>> {
        if !live() {
            return None;
        }
        Some(self.connect_with(TlsMode::Disable).await)
    }

    /// The schema that holds the seed tables: on MariaDB, the database.
    fn table(self, name: &str) -> TableRef {
        let schema = match self {
            Self::Postgres => "public",
            Self::MariaDb => "krust",
        };
        TableRef::new(schema, name)
    }

    fn type_matrix(self) -> &'static [Expected] {
        match self {
            Self::Postgres => &POSTGRES_TYPE_MATRIX,
            Self::MariaDb => &MARIADB_TYPE_MATRIX,
        }
    }

    /// The error code for a duplicate primary key.
    fn duplicate_key(self) -> &'static str {
        match self {
            Self::Postgres => "23505",
            Self::MariaDb => "1062",
        }
    }

    /// The error code for a column that does not exist, and where the error
    /// says it was found.
    fn unknown_column(self) -> (&'static str, Option<u32>) {
        match self {
            Self::Postgres => ("42703", Some(8)),
            Self::MariaDb => ("1054", None),
        }
    }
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

/// One `type_matrix` column: name, catalog type, the type and kind a result
/// set reports, the catalog kind, and the server's text for rows 1, 2, and 3.
struct Expected {
    name: &'static str,
    catalog_type: &'static str,
    statement_type: &'static str,
    statement_kind: ColumnKind,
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
        statement_kind: kind,
        kind,
        values,
    }
}

impl Expected {
    /// A result set names the wire type, which can be another kind than the
    /// catalog type: MariaDB sends a `uuid` as a string.
    const fn sent_as(mut self, kind: ColumnKind) -> Self {
        self.statement_kind = kind;
        self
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

/// The values from `dev/seed/mariadb/01_type_matrix.sql` as the `mariadb`
/// client prints them with `time_zone` set to UTC. MariaDB rewrites some
/// literals: `TIME(6)` and `DATETIME(6)` print six fraction digits, `CHAR(8)`
/// drops its padding, and an IPv4 address in `INET6` reads back mapped. Its
/// `BOOLEAN` is `TINYINT(1)`, and its `JSON` is `LONGTEXT`.
#[rustfmt::skip]
const MARIADB_TYPE_MATRIX: [Expected; 25] = {
    use ColumnKind::*;
    [
        col("id", "int(11)", "int", Integer, [Some("1"), Some("2"), Some("3")]),
        col("c_bool", "tinyint(1)", "tinyint", Integer, [Some("1"), Some("0"), None]),
        col("c_tinyint", "tinyint(4)", "tinyint", Integer, [Some("12"), Some("-128"), None]),
        col("c_smallint", "smallint(6)", "smallint", Integer, [Some("1234"), Some("-32768"), None]),
        col("c_int", "int(11)", "int", Integer, [Some("42"), Some("2147483647"), None]),
        col("c_bigint", "bigint(20)", "bigint", Integer, [Some("1234567890123"), Some("9223372036854775807"), None]),
        col("c_bigint_u", "bigint(20) unsigned", "bigint unsigned", Integer, [Some("1234567890123"), Some("18446744073709551615"), None]),
        col("c_decimal", "decimal(38,10)", "decimal", Decimal, [Some("12345.6789000000"), Some("9999999999999999999999999999.9999999999"), None]),
        col("c_float", "float", "float", Float, [Some("3.25"), Some("-1.5e-30"), None]),
        col("c_double", "double", "double", Float, [Some("2.718281828459045"), Some("1.7976931348623157e308"), None]),
        col("c_varchar", "varchar(64)", "varchar", Text, [Some("varchar value"), Some(""), None]),
        col("c_char", "char(8)", "char", Text, [Some("char"), Some("x"), None]),
        col("c_text", "text", "text", Text, [Some("plain text"), Some("NULL"), None]),
        col("c_date", "date", "date", Temporal, [Some("2026-12-12"), Some("1000-01-01"), None]),
        col("c_time", "time(6)", "time", Temporal, [Some("08:30:00.000000"), Some("-838:59:59.000000"), None]),
        col("c_datetime", "datetime(6)", "datetime", Temporal, [Some("2026-12-12 08:30:00.000000"), Some("9999-12-31 23:59:59.999999"), None]),
        col("c_timestamp", "timestamp(6)", "timestamp", Temporal, [Some("2026-12-12 01:30:00.000000"), Some("2038-01-19 03:14:07.999999"), None]),
        col("c_year", "year(4)", "year", Temporal, [Some("2026"), Some("1901"), None]),
        col("c_json", "longtext", "text", Text, [Some(r#"{"name": "krust", "tags": ["a", "b"]}"#), Some(r#"{"emoji": "🦀", "quote": "a \"b\" c", "nested": {"n": null}}"#), None]),
        col("c_blob", "blob", "blob", Binary, [Some(r"\xdeadbeef"), Some(r"\x00ff00"), None]),
        col("c_varbinary", "varbinary(16)", "varbinary", Binary, [Some(r"\x0102"), Some(r"\x"), None]),
        col("c_enum", "enum('new','paid','shipped')", "enum", Text, [Some("paid"), Some("new"), None]),
        col("c_set", "set('red','green','blue')", "set", Text, [Some("red,blue"), Some(""), None]),
        col("c_uuid", "uuid", "char", Uuid, [Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"), Some("00000000-0000-0000-0000-000000000000"), None]).sent_as(Text),
        col("c_inet6", "inet6", "char", Other, [Some("::ffff:192.168.1.10"), Some("2001:db8::1"), None]).sent_as(Text),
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
/// return the server's text for every value: `execute` takes the text the
/// server sends, `browse` the text of a statement with parameters.
async fn type_matrix_reads_back_as_server_text(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let (table, expected) = (store.table("type_matrix"), store.type_matrix());
    let set = single_rows(
        db.execute(&format!(
            "SELECT * FROM {} ORDER BY id",
            db.dialect().quote_table(&table)
        ))
        .await
        .unwrap(),
    );
    let statement_columns: Vec<_> = expected
        .iter()
        .map(|column| Column {
            name: column.name.into(),
            db_type: column.statement_type.into(),
            kind: column.statement_kind,
        })
        .collect();
    assert_eq!(set.columns(), statement_columns);
    assert_eq!(
        set.rows().map(texts).collect::<Vec<_>>(),
        expected_rows(expected)
    );

    let details = db.describe(&table).await.unwrap();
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

    // A filter makes the read a statement with parameters.
    for filter in [None, Some(cond("id", Op::Gt("0".into())))] {
        let page = db
            .browse(&Browse {
                table: table.clone(),
                columns: described.clone(),
                filter,
                sort: by_id(),
                primary_key: Vec::new(),
                limit: 10,
                offset: 0,
                seek: None,
                keep_bytes: BYTES_PREVIEW_LEN,
            })
            .await
            .unwrap();
        assert_eq!(page.columns(), described);
        assert_eq!(
            page.rows().map(texts).collect::<Vec<_>>(),
            expected_rows(expected)
        );
    }
}

/// Filters, sort, and paging on `type_matrix`, which has `id`, `c_text`,
/// `c_bigint`, and `c_json` on every store.
async fn browse_filters_sorts_and_pages(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let table = store.table("type_matrix");
    let columns: Vec<_> = db
        .describe(&table)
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
                primary_key: Vec::new(),
                limit,
                offset,
                seek: None,
                keep_bytes: BYTES_PREVIEW_LEN,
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
        // One less than the largest bigint: no rounding through a float.
        (
            cond("c_bigint", Op::Eq("9223372036854775806".into())),
            vec![],
        ),
        (
            cond("c_bigint", Op::In(vec!["1".into(), "1234567890123".into()])),
            vec!["1"],
        ),
        (cond("c_bigint", Op::In(Vec::new())), vec![]),
        (cond("c_text", Op::Contains("AIN T".into())), vec!["1"]),
        (cond("c_text", Op::StartsWith("nu".into())), vec!["2"]),
        (cond("c_text", Op::EndsWith("TEXT".into())), vec!["1"]),
        // Case is ignored on a column whose own collation keeps it, such as
        // MariaDB's `json`.
        (cond("c_json", Op::Contains("KRUST".into())), vec!["1"]),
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

    // A sort reads the column, not its text: 9 sorts before 10.
    let by_bigint = vec![Sort {
        column: "c_bigint".into(),
        direction: Direction::Desc,
    }];
    let found = ids(Some(cond("c_bigint", Op::IsNotNull)), by_bigint, 10, 0);
    assert_eq!(found.await.unwrap(), ["2", "1"]);

    // The database casts each value to the column type, and rejects text
    // that does not parse.
    let error = ids(Some(cond("c_bigint", Op::Eq("abc".into()))), by_id(), 10, 0)
        .await
        .unwrap_err();
    let SqlError::Server(error) = error else {
        panic!("expected a server error, got {error:?}");
    };
    assert!(error.message.contains("abc"), "{error:?}");
}

/// Exact counts and planner estimates, with and without a filter.
async fn counts_and_estimates_rows(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let (type_matrix, big_table) = (store.table("type_matrix"), store.table("big_table"));
    let text_null = cond("c_text", Op::IsNull);
    assert_eq!(db.count(&type_matrix, None).await.unwrap(), 3);
    assert_eq!(db.count(&type_matrix, Some(&text_null)).await.unwrap(), 1);
    let paid = cond("status", Op::Eq("paid".into()));
    assert_eq!(db.count(&big_table, Some(&paid)).await.unwrap(), 250_000);

    // The planner's guess is near the truth on an analyzed table.
    let estimate = db.estimate(&big_table, None).await.unwrap();
    assert!(
        (900_000..=1_100_000).contains(&estimate),
        "estimate {estimate}"
    );
    // Postgres keeps statistics on `status`. MariaDB keeps none unless
    // `ANALYZE ... PERSISTENT` collected them, so its guess is the scan.
    let filtered: RangeInclusive<u64> = match store {
        Store::Postgres => 200_000..=300_000,
        Store::MariaDb => 900_000..=1_100_000,
    };
    let estimate = db.estimate(&big_table, Some(&paid)).await.unwrap();
    assert!(filtered.contains(&estimate), "estimate {estimate}");
    // It is a guess on a table that was never analyzed, but never zero.
    assert!(db.estimate(&type_matrix, None).await.unwrap() > 0);

    // A value the column type cannot parse is the server's error.
    let bad = cond("c_bigint", Op::Eq("abc".into()));
    for error in [
        db.count(&type_matrix, Some(&bad)).await.unwrap_err(),
        db.estimate(&type_matrix, Some(&bad)).await.unwrap_err(),
    ] {
        assert!(matches!(error, SqlError::Server(_)), "{error:?}");
    }
}

/// Name, type, nullable, default, and comment of a column.
type ExpectedColumn = (
    &'static str,
    &'static str,
    bool,
    Option<&'static str>,
    Option<&'static str>,
);

/// What a store's catalog test creates, and what describing it must return.
struct Catalog {
    schema: &'static str,
    setup: &'static [&'static str],
    teardown: &'static str,
    tables: [(&'static str, TableKind); 2],
    columns: [ExpectedColumn; 4],
    /// Name, key columns, whether primary, whether it backs a constraint.
    indexes: [(&'static str, [&'static str; 2], bool, bool); 2],
}

/// The text of a default that the catalog returned as an expression.
fn expression(default: &Option<ColumnDefault>) -> Option<&str> {
    match default {
        None => None,
        Some(ColumnDefault::Expression(sql)) => Some(sql),
        Some(other) => panic!("expected an expression default, got {other:?}"),
    }
}

impl Store {
    /// Objects named `conformance_*`: a table `conformance_orders` with a
    /// two-column primary key, a unique index, and a view over it.
    fn catalog(self) -> Catalog {
        match self {
            // DDL in Postgres is transactional, so the rollback leaves no
            // trace.
            Self::Postgres => Catalog {
                schema: "krust_conformance",
                setup: &[
                    "BEGIN",
                    "CREATE SCHEMA krust_conformance;
                     CREATE TABLE krust_conformance.conformance_orders (
                         id bigint,
                         line integer,
                         status text NOT NULL DEFAULT 'new',
                         total numeric(12, 2),
                         PRIMARY KEY (line, id)
                     );
                     COMMENT ON COLUMN krust_conformance.conformance_orders.status IS 'Where the order is';
                     CREATE UNIQUE INDEX orders_lower_status ON krust_conformance.conformance_orders (lower(status), total);
                     CREATE VIEW krust_conformance.conformance_open_orders AS SELECT * FROM krust_conformance.conformance_orders;",
                ],
                teardown: "ROLLBACK",
                tables: [
                    ("conformance_open_orders", TableKind::View),
                    ("conformance_orders", TableKind::Table),
                ],
                columns: [
                    ("id", "bigint", false, None, None),
                    ("line", "integer", false, None, None),
                    (
                        "status",
                        "text",
                        false,
                        Some("'new'::text"),
                        Some("Where the order is"),
                    ),
                    ("total", "numeric(12,2)", true, None, None),
                ],
                indexes: [
                    ("conformance_orders_pkey", ["line", "id"], true, true),
                    ("orders_lower_status", ["lower(status)", "total"], false, false),
                ],
            },
            // MariaDB commits DDL at once, and the dev user may create
            // tables only in its own database.
            Self::MariaDb => Catalog {
                schema: "krust",
                setup: &[
                    "DROP VIEW IF EXISTS conformance_open_orders;
                     DROP TABLE IF EXISTS conformance_orders;
                     CREATE TABLE conformance_orders (
                         id bigint,
                         line int,
                         status varchar(16) NOT NULL DEFAULT 'new' COMMENT 'Where the order is',
                         total decimal(12, 2),
                         PRIMARY KEY (line, id),
                         UNIQUE KEY orders_status_total (status, total)
                     );
                     CREATE VIEW conformance_open_orders AS SELECT * FROM conformance_orders;",
                ],
                teardown: "DROP VIEW conformance_open_orders; DROP TABLE conformance_orders;",
                tables: [
                    ("conformance_open_orders", TableKind::View),
                    ("conformance_orders", TableKind::Table),
                ],
                columns: [
                    ("id", "bigint(20)", false, None, None),
                    ("line", "int(11)", false, None, None),
                    (
                        "status",
                        "varchar(16)",
                        false,
                        Some("'new'"),
                        Some("Where the order is"),
                    ),
                    ("total", "decimal(12,2)", true, None, None),
                ],
                indexes: [
                    ("orders_status_total", ["status", "total"], false, true),
                    ("PRIMARY", ["line", "id"], true, true),
                ],
            },
        }
    }
}

async fn catalog_lists_and_describes_objects(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let catalog = store.catalog();
    for sql in catalog.setup {
        db.execute(sql).await.unwrap();
    }

    let schemas = db.schemas().await.unwrap();
    assert!(schemas.contains(&catalog.schema.to_string()), "{schemas:?}");
    assert!(
        schemas.contains(&store.table("type_matrix").schema),
        "{schemas:?}"
    );
    let system = [
        "information_schema",
        "mysql",
        "performance_schema",
        "sys",
        "pg_catalog",
    ];
    assert!(
        !schemas
            .iter()
            .any(|schema| schema.starts_with("pg_") || system.contains(&schema.as_str())),
        "{schemas:?}"
    );

    let tables: Vec<TableInfo> = db
        .tables(catalog.schema)
        .await
        .unwrap()
        .into_iter()
        .filter(|table| table.name.starts_with("conformance_"))
        .collect();
    let expected = catalog.tables.map(|(name, kind)| TableInfo {
        name: name.into(),
        kind,
    });
    assert_eq!(tables, expected);

    let orders = db
        .describe(&TableRef::new(catalog.schema, "conformance_orders"))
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
                expression(&info.default),
                info.comment.as_deref(),
            )
        })
        .collect();
    assert_eq!(summary, catalog.columns);
    assert_eq!(orders.primary_key, ["line", "id"]);
    let indexes = catalog
        .indexes
        .map(|(name, columns, primary, constraint)| IndexInfo {
            name: name.into(),
            columns: columns.map(str::to_owned).to_vec(),
            unique: true,
            primary,
            constraint,
        });
    assert_eq!(orders.indexes, indexes);

    let view = db
        .describe(&TableRef::new(catalog.schema, "conformance_open_orders"))
        .await
        .unwrap();
    assert_eq!(view.columns.len(), 4);
    assert_eq!(view.primary_key, Vec::<String>::new());
    assert_eq!(view.estimated_rows, None);

    let missing = db
        .describe(&TableRef::new(catalog.schema, "no_such_table"))
        .await
        .unwrap();
    assert!(missing.columns.is_empty());
    db.execute(catalog.teardown).await.unwrap();

    let big = db.describe(&store.table("big_table")).await.unwrap();
    let estimate = big.estimated_rows.expect("big_table is analyzed");
    assert!((900_000..=1_100_000).contains(&estimate), "{estimate}");
}

async fn execute_returns_one_outcome_per_statement(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let script = match store {
        Store::Postgres => {
            "CREATE TEMP TABLE script_rows (n int);
             INSERT INTO script_rows VALUES (1), (2);
             SELECT n FROM script_rows ORDER BY n;
             DROP TABLE script_rows;"
        }
        Store::MariaDb => {
            "CREATE TEMPORARY TABLE script_rows (n int);
             INSERT INTO script_rows VALUES (1), (2);
             SELECT n FROM script_rows ORDER BY n;
             DROP TEMPORARY TABLE script_rows;"
        }
    };
    let outcomes = db.execute(script).await.unwrap();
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
    // Postgres skips the prepare step for a script, so its columns have no
    // type. MariaDB describes every result set it sends.
    let script_column = match store {
        Store::Postgres => Column {
            name: "n".into(),
            db_type: String::new(),
            kind: ColumnKind::Other,
        },
        Store::MariaDb => Column {
            name: "n".into(),
            db_type: "int".into(),
            kind: ColumnKind::Integer,
        },
    };
    assert_eq!(set.columns(), [script_column]);
    assert_eq!(firsts(&set), ["1", "2"]);

    let empty = single_rows(
        db.execute("SELECT 1 AS one FROM type_matrix WHERE 1 = 0")
            .await
            .unwrap(),
    );
    assert!(empty.is_empty());
    assert_eq!(empty.columns()[0].kind, ColumnKind::Integer);

    let (code, position) = store.unknown_column();
    let SqlError::Server(error) = db
        .execute("SELECT nope FROM type_matrix")
        .await
        .unwrap_err()
    else {
        panic!("expected a server error");
    };
    assert_eq!((error.code.as_str(), error.position), (code, position));

    // A bad statement inside a transaction reports its own error, not
    // "current transaction is aborted".
    db.execute("BEGIN").await.unwrap();
    let SqlError::Server(error) = db.execute("SELECT nope").await.unwrap_err() else {
        panic!("expected a server error");
    };
    assert_eq!(error.code, code);
    db.execute("ROLLBACK").await.unwrap();

    // A later statement's error fails the script.
    let error = db.execute("SELECT 1; SELECT nope").await.unwrap_err();
    assert!(matches!(error, SqlError::Server(_)), "{error:?}");
    let set = single_rows(db.execute("SELECT 1").await.unwrap());
    assert_eq!(firsts(&set), ["1"]);
}

async fn apply_writes_a_change_set_in_one_transaction(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let dialect = db.dialect();
    let quote = |name: &str| dialect.quote_ident(name);
    // Both quote characters, so the name breaks out of a quoted identifier
    // unless each dialect doubles its own.
    let table_name = format!(
        "we\"i`rd {}; DROP TABLE type_matrix; --",
        std::process::id()
    );
    let name_column = "na\"m`e";
    let id = match store {
        Store::Postgres => "id serial PRIMARY KEY",
        Store::MariaDb => "id int AUTO_INCREMENT PRIMARY KEY",
    };
    let columns = format!(
        "({id}, {} text, note text DEFAULT 'none')",
        quote(name_column)
    );
    let table = match store {
        Store::Postgres => {
            db.execute(&format!(
                "CREATE TEMP TABLE {} {columns}",
                quote(&table_name)
            ))
            .await
            .unwrap();
            let temp_schema = single_rows(
                db.execute(
                    "SELECT nspname::text FROM pg_namespace WHERE oid = pg_my_temp_schema()",
                )
                .await
                .unwrap(),
            );
            TableRef::new(firsts(&temp_schema).remove(0), &table_name)
        }
        // MariaDB's catalog does not show temporary tables.
        Store::MariaDb => {
            let table = store.table(&table_name);
            db.execute(&format!(
                "CREATE TABLE {} {columns}",
                dialect.quote_table(&table)
            ))
            .await
            .unwrap();
            table
        }
    };
    let details = db.describe(&table).await.unwrap();
    assert_eq!(details.primary_key, ["id"]);
    // The server fills `id`, so a new row may leave it out.
    match (store, &details.columns[0].default) {
        (Store::Postgres, Some(ColumnDefault::Expression(sql))) => {
            assert!(sql.starts_with("nextval("), "{sql}");
        }
        (Store::MariaDb, Some(ColumnDefault::AutoIncrement)) => {}
        (_, other) => panic!("id default: {other:?}"),
    }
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
                primary_key: Vec::new(),
                limit: 100,
                offset: 0,
                seek: None,
                keep_bytes: BYTES_PREVIEW_LEN,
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
    let statements = dialect.changes(&table, &changes);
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

    // A key that matches no row fails the apply, and the change before it
    // rolls back.
    let deletes = dialect.changes(
        &table,
        &[
            RowChange::Delete { key: key("2") },
            RowChange::Delete { key: key("404") },
        ],
    );
    assert_eq!(
        db.apply(&deletes).await,
        Err(SqlError::NoRow { statement: 1 })
    );
    let gone = dialect.changes(
        &table,
        &[RowChange::Update {
            key: key("404"),
            changes: vec![("note".into(), text("x"))],
        }],
    );
    assert_eq!(db.apply(&gone).await, Err(SqlError::NoRow { statement: 0 }));
    assert_eq!(read_all().await.len(), 3, "the delete of id 2 rolled back");
    assert_eq!(db.apply(&deletes[..1]).await.unwrap(), [1]);
    // An update counts the row it matched, even when no value changed.
    let same = dialect.changes(
        &table,
        &[RowChange::Update {
            key: key("3"),
            changes: vec![("note".into(), text("none"))],
        }],
    );
    assert_eq!(db.apply(&same).await.unwrap(), [1]);

    // The second insert breaks the primary key, so the first one rolls back.
    let failing = dialect.changes(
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
    assert_eq!(error.code, store.duplicate_key());
    // A value the column cannot hold fails too, instead of turning into 0.
    let bad = dialect.changes(
        &table,
        &[
            RowChange::Insert {
                values: vec![("id".into(), text("5"))],
            },
            RowChange::Update {
                key: key("3"),
                changes: vec![("id".into(), text("abc"))],
            },
        ],
    );
    let error = db.apply(&bad).await.unwrap_err();
    assert!(matches!(error, SqlError::Server(_)), "{error:?}");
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
    if store == Store::MariaDb {
        db.execute(&format!("DROP TABLE {}", dialect.quote_table(&table)))
            .await
            .unwrap();
    }
}

async fn cancel_stops_a_running_statement(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let sleep = match store {
        Store::Postgres => "SELECT pg_sleep(30)",
        Store::MariaDb => "SELECT SLEEP(30)",
    };
    let started = Instant::now();
    let sleeper = tokio::spawn({
        let db = db.clone();
        async move { db.execute(sleep).await }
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

async fn tls_modes_reach_the_server(store: Store) {
    if !live() {
        return;
    }
    let (sql, yes, no) = match store {
        Store::Postgres => (
            "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            "t",
            "f",
        ),
        Store::MariaDb => (
            "SELECT variable_value <> '' FROM information_schema.session_status
             WHERE variable_name = 'Ssl_cipher'",
            "1",
            "0",
        ),
    };
    for (mode, encrypted) in [
        (TlsMode::Disable, no),
        (TlsMode::Prefer, yes),
        (TlsMode::Require, yes),
    ] {
        let db = store.connect_with(mode).await;
        let set = single_rows(db.execute(sql).await.unwrap());
        assert_eq!(firsts(&set), [encrypted], "{mode:?}");
    }
}

/// The dev servers present self-signed certificates, which no trusted root
/// signs: Verify refuses them, while Require still connects.
async fn verify_full_checks_the_certificate(store: Store) {
    if !live() {
        return;
    }
    let error = store
        .try_connect(TlsMode::VerifyFull, "krust-dev")
        .await
        .err()
        .expect("the system's roots do not trust the dev certificate");
    let SqlError::Connection(message) = &error else {
        panic!("expected a connection error, got {error:?}");
    };
    eprintln!("{store:?}: VerifyFull: {message}");
    assert!(message.contains("certificate"), "{message}");
    store
        .try_connect(TlsMode::Require, "krust-dev")
        .await
        .unwrap();

    let missing = SqlConfig {
        ca_file: Some("no-such-ca.pem".into()),
        ..store.config(TlsMode::VerifyFull)
    };
    let error = store.connect_config(&missing, "krust-dev").await.err();
    assert!(
        matches!(&error, Some(SqlError::Connection(message))
            if message.starts_with("could not read the CA file no-such-ca.pem")),
        "{error:?}"
    );

    // The dev Postgres's certificate names `localhost`. Trusted as the CA,
    // it passes for `localhost` and fails for `127.0.0.1`. The MariaDB
    // server makes its certificate at start and keeps it in memory.
    if store != Store::Postgres {
        return;
    }
    let reader = store.connect_with(TlsMode::Disable).await;
    let pem = single_rows(
        reader
            .execute("SELECT pg_read_file(current_setting('ssl_cert_file'))")
            .await
            .unwrap(),
    );
    let ca = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(ca.path(), firsts(&pem)[0].as_bytes()).unwrap();
    let trusted = SqlConfig {
        ca_file: Some(ca.path().into()),
        ..store.config(TlsMode::VerifyFull)
    };
    let error = store.connect_config(&trusted, "krust-dev").await.err();
    let Some(SqlError::Connection(message)) = &error else {
        panic!("127.0.0.1 is not a name in the certificate: {error:?}");
    };
    eprintln!("{store:?}: VerifyFull with the CA, by IP: {message}");
    assert!(message.contains("127.0.0.1"), "{message}");
    let by_name = SqlConfig {
        host: "localhost".into(),
        ..trusted
    };
    let db = store.connect_config(&by_name, "krust-dev").await.unwrap();
    let set = single_rows(
        db.execute("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
            .await
            .unwrap(),
    );
    assert_eq!(firsts(&set), ["t"]);
}

async fn wrong_password_is_a_server_error(store: Store) {
    if !live() {
        return;
    }
    let error = store
        .try_connect(TlsMode::Disable, "wrong")
        .await
        .err()
        .expect("the login fails");
    let SqlError::Server(error) = error else {
        panic!("expected a server error, got {error:?}");
    };
    let code = match store {
        Store::Postgres => "28P01",
        Store::MariaDb => "1045",
    };
    assert_eq!(error.code, code);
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
async fn first_page_of_big_table(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let table = store.table("big_table");
    const RUNS: usize = 21;
    let mut round_trips = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        single_rows(db.execute("SELECT 1").await.unwrap());
        round_trips.push(started.elapsed());
    }
    eprintln!(
        "{store:?}: SELECT 1 through execute, {RUNS} runs: {}",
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
                    primary_key: Vec::new(),
                    limit: 500,
                    offset,
                    seek: None,
                    keep_bytes: BYTES_PREVIEW_LEN,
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
            "{store:?}: big_table OFFSET {offset} LIMIT 500, {RUNS} runs: describe + browse {}; describe {}; browse {}",
            spread(totals),
            spread(describes),
            spread(browses)
        );
    }
}

/// Time of each read the table browser makes on `big_table`: pages along a
/// scroll, in key order, sorted, filtered and searched, and the row counts.
/// Run with `--release --nocapture` to read the numbers.
async fn table_browser_reads_of_big_table(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let table = store.table("big_table");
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
            let read = query.page(&table, &columns, &details.primary_key, page, None);
            let mut runs = Vec::new();
            for _ in 0..RUNS {
                let started = Instant::now();
                let set = db.browse(&read).await.unwrap();
                runs.push(started.elapsed());
                assert!(set.len() <= PAGE_ROWS as usize);
            }
            eprintln!(
                "{store:?}: page at row {row}, {name}, {RUNS} runs: {}",
                spread(runs)
            );
            // The same page read by seeking from the last row of the page
            // before it, as the grid does while it scrolls.
            if page == 0 {
                continue;
            }
            let before = query.page(&table, &columns, &details.primary_key, page - 1, None);
            let before = db.browse(&before).await.unwrap();
            let Some(last) = before.len().checked_sub(1) else {
                continue;
            };
            let anchor = Some(Anchor::After(before.row(last)));
            let seek = query.page(&table, &columns, &details.primary_key, page, anchor);
            assert!(seek.seek.is_some(), "{name} seeks");
            let mut runs = Vec::new();
            for _ in 0..RUNS {
                let started = Instant::now();
                let set = db.browse(&seek).await.unwrap();
                runs.push(started.elapsed());
                assert!(set.len() <= PAGE_ROWS as usize);
            }
            eprintln!(
                "{store:?}: page at row {row}, {name}, seeking, {RUNS} runs: {}",
                spread(runs)
            );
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
            "{store:?}: {name}, {RUNS} runs: estimate {}; exact count {}",
            spread(estimates),
            spread(counts)
        );
    }
}

/// Keyset reads return the same pages as `OFFSET` reads, seeking forward
/// from the page before and backward from the page after. The rows hold
/// `NULL`s, ties, text that differs only in case, decimals, times, and keys
/// past 2^53, where neighbors round to the same double.
async fn keyset_pages_match_offset_pages(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let dialect = db.dialect();
    let name = format!("keyset_rows_{}", std::process::id());
    let (create, amount, at, yes, no) = match store {
        Store::Postgres => (
            "CREATE TEMP TABLE",
            "numeric(12, 2)",
            "timestamp",
            "true",
            "false",
        ),
        Store::MariaDb => ("CREATE TABLE", "decimal(12, 2)", "datetime", "1", "0"),
    };
    db.execute(&format!(
        "{create} {} (id bigint PRIMARY KEY, grp integer, name varchar(16), \
         amount {amount}, at {at}, flag boolean)",
        dialect.quote_ident(&name)
    ))
    .await
    .unwrap();
    let table = match store {
        Store::Postgres => {
            let temp_schema = single_rows(
                db.execute(
                    "SELECT nspname::text FROM pg_namespace WHERE oid = pg_my_temp_schema()",
                )
                .await
                .unwrap(),
            );
            TableRef::new(firsts(&temp_schema).remove(0), &name)
        }
        Store::MariaDb => store.table(&name),
    };
    let null_or = |null: bool, value: String| if null { "NULL".to_owned() } else { value };
    let rows: Vec<String> = (0..40u64)
        .map(|i| {
            format!(
                "({}, {}, {}, {}, {}, {})",
                9_007_199_254_740_993 + 2 * i,
                null_or(i % 7 == 0, (i % 4).to_string()),
                null_or(
                    i % 5 == 0,
                    format!("'{}'", ["b", "A", "a", "c", "B"][i as usize % 5])
                ),
                null_or(
                    i % 6 == 0,
                    format!("{}.{:02}", (i * 37) % 11, (i * 13) % 100)
                ),
                null_or(
                    i % 9 == 0,
                    format!("'2026-01-{:02} 0{}:00:00'", 1 + i % 5, i % 3)
                ),
                null_or(i % 8 == 0, if i % 3 == 0 { yes } else { no }.to_owned()),
            )
        })
        .collect();
    db.execute(&format!(
        "INSERT INTO {} VALUES {}",
        dialect.quote_table(&table),
        rows.join(", ")
    ))
    .await
    .unwrap();
    let details = db.describe(&table).await.unwrap();
    let columns: Vec<Column> = details
        .columns
        .iter()
        .map(|info| info.column.clone())
        .collect();

    const ROWS: u32 = 3;
    let sorted = |column: &str, direction| Query {
        filter: None,
        sort: Some(Sort {
            column: column.into(),
            direction,
        }),
    };
    let mut queries = vec![("key order".to_owned(), Query::default())];
    for column in ["grp", "name", "amount", "at", "flag"] {
        for direction in [Direction::Asc, Direction::Desc] {
            queries.push((format!("{column} {direction:?}"), sorted(column, direction)));
        }
    }
    queries.push((
        "grp = 1 or no name, by name desc".to_owned(),
        Query {
            filter: Some(Filter::Or(vec![
                cond("grp", Op::Eq("1".into())),
                cond("name", Op::IsNull),
            ])),
            sort: Some(Sort {
                column: "name".into(),
                direction: Direction::Desc,
            }),
        },
    ));

    for (label, query) in &queries {
        let page = |page: u64, anchor: Option<Anchor<'_>>| {
            let mut read = query.page(&table, &columns, &details.primary_key, page, anchor);
            read.limit = ROWS;
            if read.seek.is_none() {
                read.offset = page * u64::from(ROWS);
            }
            read
        };
        let mut pages: Vec<ResultSet> = Vec::new();
        loop {
            let set = db.browse(&page(pages.len() as u64, None)).await.unwrap();
            let short = set.len() < ROWS as usize;
            pages.push(set);
            if short {
                break;
            }
        }
        let read = pages.iter().map(ResultSet::len).sum::<usize>() as u64;
        let matching = db.count(&table, query.filter.as_ref()).await.unwrap();
        assert_eq!(
            read, matching,
            "{store:?}, {label}: OFFSET pages hold every row once"
        );
        assert!(
            read > u64::from(ROWS),
            "{store:?}, {label}: more than one page"
        );
        let ids: std::collections::HashSet<String> = pages.iter().flat_map(firsts).collect();
        assert_eq!(ids.len() as u64, read, "{store:?}, {label}: no row twice");

        for index in 1..pages.len() {
            let before = &pages[index - 1];
            let read = page(
                index as u64,
                Some(Anchor::After(before.row(before.len() - 1))),
            );
            assert!(read.seek.is_some(), "{store:?}, {label}: the read seeks");
            let set = db.browse(&read).await.unwrap();
            assert_eq!(
                firsts(&set),
                firsts(&pages[index]),
                "{store:?}, {label}: page {index} seeking forward"
            );
        }
        for index in 0..pages.len() - 1 {
            let after = &pages[index + 1];
            if after.is_empty() {
                continue;
            }
            let set = db
                .browse(&page(index as u64, Some(Anchor::Before(after.row(0)))))
                .await
                .unwrap();
            assert_eq!(
                firsts(&set),
                firsts(&pages[index]),
                "{store:?}, {label}: page {index} seeking backward"
            );
        }
    }

    if store == Store::MariaDb {
        db.execute(&format!("DROP TABLE {}", dialect.quote_table(&table)))
            .await
            .unwrap();
    }
}

/// A scratch table that this run alone uses, dropped and created anew.
async fn scratch(db: &dyn SqlDriver, store: Store, name: &str, columns: &str) -> TableRef {
    let table = store.table(&format!("{name}_{}", std::process::id()));
    let quoted = db.dialect().quote_table(&table);
    db.execute(&format!("DROP TABLE IF EXISTS {quoted}"))
        .await
        .unwrap();
    db.execute(&format!("CREATE TABLE {quoted} ({columns})"))
        .await
        .unwrap();
    table
}

async fn drop_table(db: &dyn SqlDriver, table: &TableRef) {
    let quoted = db.dialect().quote_table(table);
    db.execute(&format!("DROP TABLE {quoted}")).await.unwrap();
}

async fn bytes_are_written_as_they_are(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    // The last column is as narrow as its value.
    let (columns, hex) = match store {
        Store::Postgres => (
            "id int PRIMARY KEY, a bytea, b bytea",
            "encode(a, 'hex'), encode(b, 'hex')",
        ),
        Store::MariaDb => (
            "id int PRIMARY KEY, a blob, b binary(2), c bit(10)",
            "hex(a), hex(b), hex(c)",
        ),
    };
    let table = scratch(&*db, store, "bytes", columns).await;
    let quoted = db.dialect().quote_table(&table);
    let every_byte: Vec<u8> = (0..=255).collect();
    let bytes = |bytes: &[u8]| Value::Bytes(bytes.into());
    let mut values = vec![
        ("id".to_string(), Value::Text("1".into())),
        ("a".into(), bytes(&every_byte)),
        ("b".into(), bytes(&[0xde, 0xad])),
    ];
    let mut want = vec![
        every_byte
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        "dead".to_string(),
    ];
    if store == Store::MariaDb {
        values.push(("c".into(), bytes(&[2, 0xff])));
        want.push("2ff".into());
    }
    let changes = [
        RowChange::Insert { values },
        RowChange::Update {
            key: RowKey::new(vec![("id".into(), "1".into())]).unwrap(),
            changes: vec![("b".into(), bytes(&[0, 0x5c]))],
        },
    ];
    want[1] = "005c".into();
    db.apply(&db.dialect().changes(&table, &changes))
        .await
        .unwrap();
    let read = single_rows(
        db.execute(&format!("SELECT {hex} FROM {quoted}"))
            .await
            .unwrap(),
    );
    let read: Vec<_> = texts(read.row(0))
        .into_iter()
        .map(|text| text.unwrap().to_lowercase())
        .collect();
    assert_eq!(read, want);
    drop_table(&*db, &table).await;
}

/// The text of a float writes the same float again.
async fn floats_read_back_as_they_are(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let float = match store {
        Store::Postgres => "real",
        Store::MariaDb => "float",
    };
    let columns = format!("id int PRIMARY KEY, f {float}, copy {float}");
    let table = scratch(&*db, store, "floats", &columns).await;
    let quoted = db.dialect().quote_table(&table);
    db.execute(&format!(
        "INSERT INTO {quoted} (id, f) VALUES (1, 123456.789), (2, 0.1), (3, 16777216), \
         (4, 33333334), (5, 1e-10), (6, 3.40282e38), (7, -0.33333334), (8, 1e15)"
    ))
    .await
    .unwrap();
    let details = db.describe(&table).await.unwrap();
    let columns: Vec<_> = details.columns.iter().map(|c| c.column.clone()).collect();
    let page = Query::default().page(&table, &columns, &details.primary_key, 0, None);
    let read = db.browse(&page).await.unwrap();
    assert_eq!(read.row(1)[1], Cell::Text("0.1".into()));
    let changes: Vec<_> = read
        .rows()
        .map(|row| {
            let [id, f] = [0, 1].map(|at| texts(row)[at].clone().unwrap());
            RowChange::Update {
                key: RowKey::new(vec![("id".into(), id)]).unwrap(),
                changes: vec![("copy".into(), Value::Text(f))],
            }
        })
        .collect();
    db.apply(&db.dialect().changes(&table, &changes))
        .await
        .unwrap();
    let count = format!("SELECT count(*) FROM {quoted} WHERE f = copy");
    let same = single_rows(db.execute(&count).await.unwrap());
    assert_eq!(firsts(&same), ["8"]);
    drop_table(&*db, &table).await;
}

async fn describe_tells_the_columns_that_the_server_computes(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let (columns, want): (_, &[bool]) = match store {
        Store::Postgres => (
            "id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
             n int GENERATED BY DEFAULT AS IDENTITY,
             name text DEFAULT upper('x'),
             upper_name text GENERATED ALWAYS AS (upper(name)) STORED",
            &[true, false, false, true],
        ),
        Store::MariaDb => (
            "id int AUTO_INCREMENT PRIMARY KEY,
             name varchar(20) DEFAULT (upper('x')),
             upper_name varchar(20) AS (upper(name)) STORED,
             lower_name varchar(20) AS (lower(name)) VIRTUAL,
             at timestamp NOT NULL DEFAULT current_timestamp() ON UPDATE current_timestamp()",
            &[false, false, true, true, false],
        ),
    };
    let table = scratch(&*db, store, "generated", columns).await;
    let generated = |columns: &[ColumnInfo]| -> Vec<bool> {
        columns.iter().map(|info| info.generated).collect()
    };
    let details = db.describe(&table).await.unwrap();
    assert_eq!(generated(&details.columns), want);
    let catalog = db
        .catalog_tables(std::slice::from_ref(&table.schema))
        .await
        .unwrap();
    let listed = catalog.iter().find(|listed| listed.name == table.name);
    assert_eq!(generated(&listed.unwrap().columns), want);
    drop_table(&*db, &table).await;
}

/// A cut row that is pasted into a new row keeps its key, also when the new
/// row was there before the cut.
async fn a_new_row_takes_the_key_of_a_deleted_one(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let table = scratch(&*db, store, "key_moves", "id int PRIMARY KEY, name text").await;
    let quoted = db.dialect().quote_table(&table);
    db.execute(&format!("INSERT INTO {quoted} VALUES (1, 'old')"))
        .await
        .unwrap();
    let columns = vec!["id".to_string(), "name".into()];
    let mut edits = Edits::new(columns, &["id".into()]).unwrap();
    let draft = edits.add_draft();
    let text = |text: &str| Some(Value::Text(text.into()));
    edits.set_draft(draft, 0, text("1"));
    edits.set_draft(draft, 1, text("new"));
    edits.set_deleted(&[Cell::Text("1".into()), Cell::Text("old".into())], true);
    let statements: Vec<_> = edits
        .statements(db.dialect(), &table)
        .into_iter()
        .map(|(_, statement)| statement)
        .collect();
    assert_eq!(db.apply(&statements).await.unwrap(), [1, 1]);
    let rows = single_rows(
        db.execute(&format!("SELECT name FROM {quoted}"))
            .await
            .unwrap(),
    );
    assert_eq!(firsts(&rows), ["new"]);
    drop_table(&*db, &table).await;
}

/// The grid holds the start of a long binary value; an action that keeps the
/// value reads the rest by the row's key, which may have several columns.
async fn long_bytes_are_read_whole_by_key(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let kind = match store {
        Store::Postgres => "bytea",
        Store::MariaDb => "blob",
    };
    let columns = format!("a int, b varchar(20), data {kind}, more {kind}, PRIMARY KEY (a, b)");
    let table = scratch(&*db, store, "whole", &columns).await;
    let long = |seed: u8| (0..300).map(|n| n as u8 ^ seed).collect::<Vec<u8>>();
    let insert = |a: &str, b: &str, data: Vec<u8>| RowChange::Insert {
        values: vec![
            ("a".into(), Value::Text(a.into())),
            ("b".into(), Value::Text(b.into())),
            ("data".into(), Value::Bytes(data)),
        ],
    };
    let changes = [
        insert("1", "x", long(1)),
        insert("1", "y", long(2)),
        insert("2", "x", vec![7]),
    ];
    db.apply(&db.dialect().changes(&table, &changes))
        .await
        .unwrap();
    let details = db.describe(&table).await.unwrap();
    let columns: Vec<_> = details.columns.iter().map(|c| c.column.clone()).collect();
    let rows = PageCache::new(1)
        .rows([0..1, 1..3])
        .read(
            &*db,
            &Query::default(),
            &table,
            &columns,
            &details.primary_key,
            10,
        )
        .await
        .unwrap();
    let data = |rows: &Rows| -> Vec<Cell> { rows.iter().map(|(_, row)| row[2].clone()).collect() };
    assert!(data(&rows)[..2].iter().all(Cell::is_cut));
    assert_eq!(rows.cut_bytes(0..4), 600);
    assert_eq!(rows.cut_bytes(3..4), 0);
    let whole = |rows: Rows| rows.read_whole(&*db, &table, &columns, &details.primary_key, 0..4);
    let read = whole(rows.clone()).await.unwrap();
    let want = [long(1), long(2), vec![7]].map(|bytes| Cell::Bytes {
        len: bytes.len() as u64,
        preview: bytes,
    });
    assert_eq!(data(&read), want);
    assert_eq!(read.cut_bytes(0..4), 0);

    // Another client wrote a value of the same length, then took the row.
    let quoted = db.dialect().quote_table(&table);
    for change in [
        format!(
            "UPDATE {quoted} SET data = repeat('z', 300){} WHERE b = 'y'",
            match store {
                Store::Postgres => "::bytea",
                Store::MariaDb => "",
            }
        ),
        format!("DELETE FROM {quoted} WHERE b = 'y'"),
    ] {
        db.execute(&change).await.unwrap();
        assert!(matches!(whole(rows.clone()).await, Err(RowsError::Changed)));
    }
    drop_table(&*db, &table).await;
}

/// An action on rows that the grid does not hold reads them, up to a limit.
#[allow(clippy::single_range_in_vec_init)] // `0..MAX` is one range, not many rows.
async fn rows_at_positions_are_read_up_to_a_limit(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let table = store.table("big_table");
    let columns = [Column {
        name: "id".into(),
        db_type: "bigint".into(),
        kind: ColumnKind::Integer,
    }];
    let query = Query {
        filter: None,
        sort: Some(Sort {
            column: "id".into(),
            direction: Direction::Desc,
        }),
    };
    let key = ["id".to_string()];
    let read = async |ranges, limit| {
        PageCache::new(1)
            .rows(ranges)
            .read(&*db, &query, &table, &columns, &key, limit)
            .await
    };
    // Across a page boundary, and past the end of the table.
    let rows = read(vec![1_498..1_502, 999_999..u64::MAX], 5)
        .await
        .unwrap();
    let ids: Vec<_> = rows.iter().map(|(_, cells)| cells[0].clone()).collect();
    let want = ["998502", "998501", "998500", "998499", "1"];
    assert_eq!(ids, want.map(|id| Cell::Text(id.into())));
    assert_eq!(rows.end(), Some(1_000_000));
    assert!(matches!(
        read(vec![0..u64::MAX], 5_000).await,
        Err(RowsError::TooMany)
    ));
}

/// The rows behind a foreign key: the referenced row first, then the rows
/// after it in key order over several pages, without a gap or a repeat. The
/// key is composite, not the primary key, and its text differs only in case
/// or starts with the same letters.
async fn referenced_rows_start_at_the_key(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let dialect = db.dialect();
    let table = store.table(&format!("referenced_rows_{}", std::process::id()));
    let quoted = dialect.quote_table(&table);
    db.execute(&format!(
        "CREATE TABLE {quoted} (id bigint PRIMARY KEY, tenant integer NOT NULL, \
         code varchar(16), note varchar(32), UNIQUE (tenant, code))"
    ))
    .await
    .unwrap();
    // 3 tenants with 60 codes each, and rows without a code, which no
    // foreign key can point at.
    let rows: Vec<String> = (0..183u64)
        .map(|i| {
            let code = match i % 61 {
                60 => "NULL".into(),
                n => format!("'k{:02}'", (n * 37) % 60),
            };
            format!(
                "({}, {}, {code}, 'note {i}')",
                9_007_199_254_740_993 + i,
                i / 61
            )
        })
        .collect();
    db.execute(&format!("INSERT INTO {quoted} VALUES {}", rows.join(", ")))
        .await
        .unwrap();
    let details = db.describe(&table).await.unwrap();
    let pair = |column: &str, referenced: &str| ForeignKeyColumn {
        column: column.into(),
        referenced_column: referenced.into(),
    };
    let key = |columns| ForeignKey {
        name: "fk".into(),
        columns,
        referenced_table: table.clone(),
        on_delete: ReferentialAction::NoAction,
        on_update: ReferentialAction::NoAction,
        options: KeyOptions::default(),
    };
    let read_all = async |rows: &ReferencedRows, first: Browse| {
        let mut read = first;
        let mut all: Vec<Vec<Cell>> = Vec::new();
        loop {
            let page = db.browse(&read).await.unwrap();
            all.extend(page.rows().map(<[Cell]>::to_vec));
            if page.len() < REFERENCED_PAGE_ROWS as usize {
                return all;
            }
            read = rows.after(&read, all.last().unwrap(), all.len());
        }
    };
    let text = |cell: &Cell| match cell {
        Cell::Text(text) => text.clone(),
        other => panic!("{other:?} is not text"),
    };

    let composite = ReferencedRows::new(
        &key(vec![pair("t", "tenant"), pair("c", "code")]),
        &[],
        &details,
    );
    let read = read_all(&composite, composite.from_key(&["1".into(), "k58".into()])).await;
    let keys: Vec<(String, String)> = read
        .iter()
        .map(|row| (text(&row[1]), text(&row[2])))
        .collect();
    let mut expected = vec![
        ("1".to_owned(), "k58".to_owned()),
        ("1".into(), "k59".into()),
    ];
    expected.extend((0..60).map(|n| ("2".to_owned(), format!("k{n:02}"))));
    assert_eq!(keys, expected, "{store:?}");

    let exact = db
        .browse(&composite.exact(&[(0, "2"), (1, "k07")]))
        .await
        .unwrap();
    assert_eq!(exact.len(), 1, "{store:?}");

    // Past 2^53, where neighbors round to the same double.
    let single = ReferencedRows::new(&key(vec![pair("ref", "id")]), &[], &details);
    let start = 9_007_199_254_740_993u64 + 100;
    let read = read_all(&single, single.from_key(&[start.to_string()])).await;
    let ids: Vec<String> = read.iter().map(|row| text(&row[0])).collect();
    let expected: Vec<String> = (0..83).map(|n| (start + n).to_string()).collect();
    assert_eq!(ids, expected, "{store:?}");

    // A search looks in the key and the text columns.
    let read = read_all(&single, single.matching("NOTE 18")).await;
    let ids: Vec<String> = read.iter().map(|row| text(&row[0])).collect();
    let expected: Vec<String> = [18, 180, 181, 182]
        .map(|n| (9_007_199_254_740_993u64 + n).to_string())
        .to_vec();
    assert_eq!(ids, expected, "{store:?}");
    assert_eq!(
        read_all(&single, single.matching("740993")).await.len(),
        1,
        "{store:?}"
    );

    db.execute(&format!("DROP TABLE {quoted}")).await.unwrap();
}

async fn describe_reads_single_and_composite_foreign_keys(store: Store) {
    let Some(db) = store.connect().await else {
        return;
    };
    let dialect = db.dialect();
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000;
    let suffix = format!("{}_{unique}", std::process::id());
    let parent = store.table(&format!("f5_fk_parent_{suffix}"));
    let child = store.table(&format!("f5_fk_child_{suffix}"));
    let q_parent = dialect.quote_table(&parent);
    let q_child = dialect.quote_table(&child);
    let single = format!("fk_{suffix}_a_single");
    let composite = format!("fk_{suffix}_b_composite");
    let own = format!("fk_{suffix}_c_self");
    let fk_single = dialect.quote_ident(&single);
    let fk_composite = dialect.quote_ident(&composite);
    let fk_self = dialect.quote_ident(&own);

    db.execute(&format!(
        "CREATE TABLE {q_parent} (
            id integer NOT NULL,
            tenant_id integer NOT NULL,
            code varchar(32) NOT NULL,
            PRIMARY KEY (id),
            UNIQUE (code, tenant_id)
        )"
    ))
    .await
    .unwrap();
    // The single key leaves its rules out, so each store reports its own
    // default; the others name theirs.
    let child_created = db
        .execute(&format!(
            "CREATE TABLE {q_child} (
                parent_id integer NOT NULL,
                line_no integer NOT NULL,
                ref_tenant integer NOT NULL,
                ref_code varchar(32) NOT NULL,
                prev_line integer,
                PRIMARY KEY (parent_id, line_no),
                CONSTRAINT {fk_single} FOREIGN KEY (parent_id) REFERENCES {q_parent} (id),
                CONSTRAINT {fk_composite} FOREIGN KEY (ref_code, ref_tenant)
                    REFERENCES {q_parent} (code, tenant_id)
                    ON DELETE CASCADE ON UPDATE NO ACTION,
                CONSTRAINT {fk_self} FOREIGN KEY (parent_id, prev_line)
                    REFERENCES {q_child} (parent_id, line_no)
                    ON DELETE RESTRICT ON UPDATE CASCADE
            )"
        ))
        .await;

    let described = match child_created {
        Ok(_) => Ok((
            db.describe(&parent).await,
            db.describe(&child).await,
            db.referenced_by(&parent).await,
            db.referenced_by(&child).await,
        )),
        Err(error) => Err(error),
    };

    db.execute(&format!(
        "DROP TABLE IF EXISTS {q_child}; DROP TABLE IF EXISTS {q_parent};"
    ))
    .await
    .unwrap();

    let (parent_details, child_details, parent_users, child_users) = described.unwrap();
    let parent_details = parent_details.unwrap();
    let child_details = child_details.unwrap();

    let pairs = |pairs: &[(&str, &str)]| -> Vec<ForeignKeyColumn> {
        pairs
            .iter()
            .map(|(column, referenced_column)| ForeignKeyColumn {
                column: (*column).into(),
                referenced_column: (*referenced_column).into(),
            })
            .collect()
    };
    // Postgres defaults to NO ACTION; MariaDB reports a rule left out as
    // RESTRICT.
    let unnamed_rule = match store {
        Store::Postgres => ReferentialAction::NoAction,
        Store::MariaDb => ReferentialAction::Restrict,
    };
    let single_key = ForeignKey {
        name: single,
        columns: pairs(&[("parent_id", "id")]),
        referenced_table: parent.clone(),
        on_delete: unnamed_rule,
        on_update: unnamed_rule,
        options: KeyOptions::default(),
    };
    let composite_key = ForeignKey {
        name: composite,
        columns: pairs(&[("ref_code", "code"), ("ref_tenant", "tenant_id")]),
        referenced_table: parent.clone(),
        on_delete: ReferentialAction::Cascade,
        on_update: ReferentialAction::NoAction,
        options: KeyOptions::default(),
    };
    let self_key = ForeignKey {
        name: own,
        columns: pairs(&[("parent_id", "parent_id"), ("prev_line", "line_no")]),
        referenced_table: child.clone(),
        on_delete: ReferentialAction::Restrict,
        on_update: ReferentialAction::Cascade,
        options: KeyOptions::default(),
    };

    assert!(parent_details.foreign_keys.is_empty());
    assert_eq!(child_details.primary_key, ["parent_id", "line_no"]);
    assert_eq!(
        child_details.foreign_keys,
        [single_key.clone(), composite_key.clone(), self_key]
    );
    // The parent is used by both keys of the child. The child's key on
    // itself is in its own foreign keys, not in its users.
    assert_eq!(
        parent_users.unwrap(),
        [single_key, composite_key].map(|key| ReferencingKey {
            table: child.clone(),
            key,
        })
    );
    assert_eq!(child_users.unwrap(), []);
}

/// One test per check and store, such as `mariadb::cancel_stops_a_running_statement`.
macro_rules! for_each_store {
    ($($check:ident),* $(,)?) => {
        mod postgres {
            $(
                #[tokio::test]
                async fn $check() {
                    super::$check(super::Store::Postgres).await;
                }
            )*
        }

        mod mariadb {
            $(
                #[tokio::test]
                async fn $check() {
                    super::$check(super::Store::MariaDb).await;
                }
            )*
        }
    };
}

for_each_store!(
    type_matrix_reads_back_as_server_text,
    browse_filters_sorts_and_pages,
    counts_and_estimates_rows,
    catalog_lists_and_describes_objects,
    execute_returns_one_outcome_per_statement,
    apply_writes_a_change_set_in_one_transaction,
    cancel_stops_a_running_statement,
    tls_modes_reach_the_server,
    verify_full_checks_the_certificate,
    wrong_password_is_a_server_error,
    first_page_of_big_table,
    table_browser_reads_of_big_table,
    keyset_pages_match_offset_pages,
    referenced_rows_start_at_the_key,
    floats_read_back_as_they_are,
    describe_tells_the_columns_that_the_server_computes,
    a_new_row_takes_the_key_of_a_deleted_one,
    bytes_are_written_as_they_are,
    long_bytes_are_read_whole_by_key,
    rows_at_positions_are_read_up_to_a_limit,
    describe_reads_single_and_composite_foreign_keys,
);
