//! The Postgres driver, over tokio-postgres.

mod text;
mod tls;

use std::{collections::HashMap, net::SocketAddr, pin::pin, time::Duration};

use async_trait::async_trait;
use futures_util::TryStreamExt as _;
use tokio::sync::Mutex;
use tokio_postgres::{
    CancelToken, Client, Row, SimpleQueryMessage,
    error::{ErrorPosition, SqlState},
    types::{FromSql, ToSql},
};
use tokio_postgres_rustls::MakeRustlsConnect;

use self::text::BoundParam;
use super::{
    Browse, ColumnDefault, ColumnInfo, Deferrable, Dialect, ForeignKey, ForeignKeyColumn,
    IndexInfo, KeyOptions, NamedType, Outcome, ReferencingKey, ReferentialAction, Result,
    ServerError, SqlDriver, SqlError, Statement, TableDetails, TableInfo, TableKind, TableRef,
    query::{CatalogKey, CatalogTable},
};
use crate::model::{Column, ColumnKind, Filter, ResultSet, Secret, SqlConfig};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct PgDriver {
    /// Held for the length of each call, so a transaction in [`apply`] owns
    /// the session until it ends.
    ///
    /// [`apply`]: SqlDriver::apply
    client: Mutex<Client>,
    cancel: CancelToken,
    tls: MakeRustlsConnect,
}

impl PgDriver {
    /// Connects to `config.host` on `config.port`.
    ///
    /// Run this on the core tokio runtime ([`crate::spawn`]): the connection's
    /// I/O task stays on the runtime that connects.
    pub async fn connect(config: &SqlConfig, password: Option<&Secret>) -> Result<Self> {
        Self::connect_via(config, password, None).await
    }

    /// Connects to Postgres, dialing `tunnel_addr` when an SSH tunnel is in use
    /// while still verifying `TlsMode::VerifyFull` certificates against
    /// `config.host`.
    pub(crate) async fn connect_via(
        config: &SqlConfig,
        password: Option<&Secret>,
        tunnel_addr: Option<SocketAddr>,
    ) -> Result<Self> {
        let mut options = tokio_postgres::Config::new();
        let (dial_host, dial_port) = match tunnel_addr {
            Some(addr) => (addr.ip().to_string(), addr.port()),
            None => (config.host.clone(), config.port),
        };
        options
            .host(&dial_host)
            .port(dial_port)
            .user(&config.user)
            .application_name("krust")
            .ssl_mode(tls::ssl_mode(config.tls))
            .connect_timeout(CONNECT_TIMEOUT);
        if let Some(database) = &config.database {
            options.dbname(database);
        }
        if let Some(password) = password {
            options.password(password.expose());
        }
        let tls_host_override = tunnel_addr.is_some().then_some(config.host.as_str());
        let tls = tls::connector(config, tls_host_override)?;
        let (client, connection) = options.connect(tls.clone()).await.map_err(sql_error)?;
        tokio::spawn(connection);
        Ok(Self {
            cancel: client.cancel_token(),
            client: Mutex::new(client),
            tls,
        })
    }

    async fn query(&self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<Vec<Row>> {
        let client = self.client.lock().await;
        client.query(sql, params).await.map_err(sql_error)
    }

    /// Runs a built statement.
    async fn query_statement(&self, statement: &Statement) -> Result<Vec<Row>> {
        let client = self.client.lock().await;
        client
            .query_raw(&statement.sql, params(statement))
            .await
            .map_err(sql_error)?
            .try_collect()
            .await
            .map_err(sql_error)
    }
}

#[async_trait]
impl SqlDriver for PgDriver {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    async fn databases(&self) -> Result<Vec<String>> {
        let rows = self
            .query(
                "SELECT datname FROM pg_database
                 WHERE NOT datistemplate AND datallowconn
                 ORDER BY datname",
                &[],
            )
            .await?;
        rows.iter().map(|row| get(row, 0)).collect()
    }

    async fn current_database(&self) -> Result<Option<String>> {
        let rows = self.query("SELECT current_database()", &[]).await?;
        rows.first()
            .map(|row| get::<Option<String>>(row, 0))
            .transpose()
            .map(Option::flatten)
    }

    async fn use_schema(&self, schema: &str) -> Result<()> {
        let sql = format!(
            "SET search_path TO {}",
            Dialect::Postgres.quote_ident(schema)
        );
        let client = self.client.lock().await;
        client.batch_execute(&sql).await.map_err(sql_error)?;
        Ok(())
    }

    async fn schemas(&self) -> Result<Vec<String>> {
        let rows = self
            .query(
                r"SELECT nspname FROM pg_namespace
                  WHERE nspname <> 'information_schema' AND nspname NOT LIKE 'pg\_%'
                    AND has_schema_privilege(oid, 'USAGE')
                  ORDER BY nspname",
                &[],
            )
            .await?;
        rows.iter().map(|row| get(row, 0)).collect()
    }

    async fn tables(&self, schema: &str) -> Result<Vec<TableInfo>> {
        let rows = self
            .query(
                "SELECT c.relname, c.relkind
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
                   AND NOT c.relispartition
                 ORDER BY c.relname",
                &[&schema],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(TableInfo {
                    name: get(row, 0)?,
                    kind: pg_table_kind(get(row, 1)?),
                })
            })
            .collect()
    }

    async fn catalog_tables(&self, schemas: &[String]) -> Result<Vec<CatalogTable>> {
        if schemas.is_empty() {
            return Ok(Vec::new());
        }
        let schema_order: HashMap<&str, usize> = schemas
            .iter()
            .enumerate()
            .map(|(index, schema)| (schema.as_str(), index))
            .collect();
        let table_rows = self
            .query(
                "SELECT n.nspname::text, c.relname::text, c.relkind
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname::text = ANY($1)
                   AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
                   AND NOT c.relispartition
                 ORDER BY n.nspname, c.relname",
                &[&schemas],
            )
            .await?;
        let mut tables: Vec<CatalogTable> = table_rows
            .iter()
            .map(|row| {
                Ok(CatalogTable {
                    schema: get(row, 0)?,
                    name: get(row, 1)?,
                    kind: pg_table_kind(get(row, 2)?),
                    columns: Vec::new(),
                    keys: Vec::new(),
                })
            })
            .collect::<Result<_>>()?;
        tables.sort_by(|left, right| {
            let left_rank = schema_order
                .get(left.schema.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            let right_rank = schema_order
                .get(right.schema.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            left_rank
                .cmp(&right_rank)
                .then_with(|| left.name.cmp(&right.name))
        });

        let index: HashMap<(String, String), usize> = tables
            .iter()
            .enumerate()
            .map(|(i, table)| ((table.schema.clone(), table.name.clone()), i))
            .collect();

        let column_rows = self
            .query(
                &format!(
                    "SELECT n.nspname::text, c.relname::text,
                        a.attname, format_type(a.atttypid, a.atttypmod),
                        CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END,
                        t.typcategory, NOT a.attnotnull,
                        pg_get_expr(d.adbin, d.adrelid), col_description(a.attrelid, a.attnum),
                        a.attidentity <> '', {PG_GENERATED}
                 FROM pg_class c
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_attribute a ON a.attrelid = c.oid
                 JOIN pg_type t ON t.oid = a.atttypid
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 WHERE n.nspname::text = ANY($1)
                   AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
                   AND NOT c.relispartition
                   AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY n.nspname, c.relname, a.attnum"
                ),
                &[&schemas],
            )
            .await?;
        for row in &column_rows {
            let schema: String = get(row, 0)?;
            let name: String = get(row, 1)?;
            if let Some(&table_index) = index.get(&(schema, name)) {
                tables[table_index].columns.push(pg_column_info(row, 2)?);
            }
        }

        // A foreign key needs a unique index over whole columns and every
        // row, checked at once.
        let key_rows = self
            .query(
                "SELECT n.nspname::text, c.relname::text, i.indisprimary,
                        ARRAY(SELECT a.attname::text
                              FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
                              JOIN pg_attribute a
                                ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                              WHERE k.ord <= i.indnkeyatts
                              ORDER BY k.ord)
                 FROM pg_index i
                 JOIN pg_class c ON c.oid = i.indrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname::text = ANY($1)
                   AND i.indisunique AND i.indimmediate AND i.indisvalid
                   AND i.indpred IS NULL AND i.indexprs IS NULL
                 ORDER BY n.nspname, c.relname, i.indisprimary DESC, i.indexrelid",
                &[&schemas],
            )
            .await?;
        for row in &key_rows {
            if let Some(&table_index) = index.get(&(get(row, 0)?, get(row, 1)?)) {
                tables[table_index].keys.push(CatalogKey {
                    primary: get(row, 2)?,
                    columns: get(row, 3)?,
                });
            }
        }
        Ok(tables)
    }

    async fn named_types(&self) -> Result<Vec<NamedType>> {
        let rows = self
            .query(
                r"SELECT n.nspname::text, format_type(t.oid, NULL)
                  FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                  WHERE t.typtype IN ('e', 'd')
                    AND n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\_%'
                    AND has_type_privilege(t.oid, 'USAGE')
                  ORDER BY n.nspname, t.typname",
                &[],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(NamedType {
                    schema: get(row, 0)?,
                    sql: get(row, 1)?,
                })
            })
            .collect()
    }

    async fn describe(&self, table: &TableRef) -> Result<TableDetails> {
        let relation = self
            .query(
                "SELECT c.oid,
                        CASE WHEN c.relkind IN ('r', 'p', 'm') AND c.reltuples >= 0
                             THEN c.reltuples::float8 END,
                        c.relkind
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = $1 AND c.relname = $2",
                &[&table.schema, &table.name],
            )
            .await?;
        let Some(relation) = relation.first() else {
            return Ok(TableDetails {
                columns: Vec::new(),
                primary_key: Vec::new(),
                foreign_keys: Vec::new(),
                indexes: Vec::new(),
                estimated_rows: None,
                kind: TableKind::Table,
            });
        };
        let oid: u32 = get(relation, 0)?;
        let estimated_rows = get::<Option<f64>>(relation, 1)?.map(|rows| rows as u64);

        let columns = self
            .query(
                &format!(
                    "SELECT a.attname, format_type(a.atttypid, a.atttypmod),
                        CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END,
                        t.typcategory, NOT a.attnotnull,
                        pg_get_expr(d.adbin, d.adrelid), col_description(a.attrelid, a.attnum),
                        a.attidentity <> '', {PG_GENERATED}
                 FROM pg_attribute a
                 JOIN pg_type t ON t.oid = a.atttypid
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY a.attnum"
                ),
                &[&oid],
            )
            .await?
            .iter()
            .map(|row| pg_column_info(row, 0))
            .collect::<Result<_>>()?;

        let primary_key = self
            .query(
                "SELECT a.attname
                 FROM pg_index i
                 CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
                 JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                 WHERE i.indrelid = $1 AND i.indisprimary
                 ORDER BY k.ord",
                &[&oid],
            )
            .await?
            .iter()
            .map(|row| get(row, 0))
            .collect::<Result<_>>()?;

        let foreign_keys = self
            .query(&foreign_keys_sql("c.conrelid = $1"), &[&oid])
            .await?
            .iter()
            .map(|row| pg_foreign_key(row, 2))
            .collect::<Result<_>>()?;

        // A key column that is an expression has attnum 0 and no attribute,
        // so it falls back to the expression text.
        let indexes = self
            .query(
                "SELECT ic.relname, i.indisunique, i.indisprimary,
                        ARRAY(SELECT COALESCE(a.attname::text, pg_get_indexdef(i.indexrelid, k.ord::int, true))
                              FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
                              LEFT JOIN pg_attribute a
                                ON a.attrelid = i.indrelid AND a.attnum = k.attnum AND k.attnum > 0
                              WHERE k.ord <= i.indnkeyatts
                              ORDER BY k.ord),
                        EXISTS(SELECT 1 FROM pg_constraint k
                               WHERE k.conindid = i.indexrelid AND k.conrelid = i.indrelid
                                 AND k.contype IN ('p', 'u', 'x'))
                 FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid
                 WHERE i.indrelid = $1
                 ORDER BY ic.relname",
                &[&oid],
            )
            .await?
            .iter()
            .map(|row| {
                Ok(IndexInfo {
                    name: get(row, 0)?,
                    unique: get(row, 1)?,
                    primary: get(row, 2)?,
                    columns: get(row, 3)?,
                    constraint: get(row, 4)?,
                })
            })
            .collect::<Result<_>>()?;

        Ok(TableDetails {
            columns,
            primary_key,
            foreign_keys,
            indexes,
            estimated_rows,
            kind: pg_table_kind(get(relation, 2)?),
        })
    }

    async fn referenced_by(&self, table: &TableRef) -> Result<Vec<ReferencingKey>> {
        let sql = foreign_keys_sql(
            "c.confrelid = (SELECT r.oid FROM pg_class r
                            JOIN pg_namespace rn ON rn.oid = r.relnamespace
                            WHERE rn.nspname = $1 AND r.relname = $2)
             AND c.conrelid <> c.confrelid",
        );
        self.query(&sql, &[&table.schema, &table.name])
            .await?
            .iter()
            .map(|row| {
                Ok(ReferencingKey {
                    table: TableRef::new(get::<String>(row, 0)?, get::<String>(row, 1)?),
                    key: pg_foreign_key(row, 2)?,
                })
            })
            .collect()
    }

    async fn execute(&self, sql: &str) -> Result<Vec<Outcome>> {
        let client = self.client.lock().await;
        // The simple query protocol returns each value as the server's text
        // but leaves out the column types, so prepare the statement first to
        // read them. A script with several statements cannot be prepared, and
        // a failed prepare would abort an open transaction, so SQL with a `;`
        // before its end skips this step and its columns get
        // `ColumnKind::Other`.
        let mut prepared = None;
        if !sql.trim_end().trim_end_matches(';').contains(';') {
            let statement = client.prepare(sql).await.map_err(sql_error)?;
            let columns: Vec<Column> = statement
                .columns()
                .iter()
                .map(|column| Column {
                    name: column.name().to_owned(),
                    db_type: text::type_name(column.type_()),
                    kind: text::type_kind(column.type_()),
                })
                .collect();
            prepared = Some(columns);
        }
        let mut messages = pin!(client.simple_query_raw(sql).await.map_err(sql_error)?);
        let mut outcomes = Vec::new();
        let mut rows: Option<(ResultSet, Vec<ColumnKind>)> = None;
        while let Some(message) = messages.try_next().await.map_err(sql_error)? {
            match message {
                SimpleQueryMessage::RowDescription(described) => {
                    let columns = prepared
                        .take()
                        .filter(|columns| columns.len() == described.len())
                        .unwrap_or_else(|| {
                            described
                                .iter()
                                .map(|column| Column {
                                    name: column.name().to_owned(),
                                    db_type: String::new(),
                                    kind: ColumnKind::Other,
                                })
                                .collect()
                        });
                    let kinds = columns.iter().map(|column| column.kind).collect();
                    rows = Some((ResultSet::new(columns), kinds));
                }
                SimpleQueryMessage::Row(row) => {
                    let (set, kinds) = rows
                        .as_mut()
                        .expect("the server describes the columns before the rows");
                    set.push_row(
                        kinds
                            .iter()
                            .enumerate()
                            .map(|(index, kind)| text::cell(*kind, row.get(index))),
                    );
                }
                SimpleQueryMessage::CommandComplete(count) => {
                    outcomes.push(match rows.take() {
                        Some((set, _)) => Outcome::Rows(set),
                        None => Outcome::Affected(count),
                    });
                }
                _ => {}
            }
        }
        Ok(outcomes)
    }

    async fn browse(&self, browse: &Browse) -> Result<ResultSet> {
        let statement = Dialect::Postgres.browse(browse);
        let client = self.client.lock().await;
        let mut stream = pin!(
            client
                .query_raw(&statement.sql, params(&statement))
                .await
                .map_err(sql_error)?
        );
        let mut set = ResultSet::new(browse.columns.clone());
        while let Some(row) = stream.try_next().await.map_err(sql_error)? {
            let cells = browse
                .columns
                .iter()
                .enumerate()
                .map(|(index, column)| {
                    let text = get(&row, index)?;
                    Ok(text::cell_keeping(column.kind, text, browse.keep_bytes))
                })
                .collect::<Result<Vec<_>>>()?;
            set.push_row(cells);
        }
        Ok(set)
    }

    async fn count(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64> {
        let rows = self
            .query_statement(&Dialect::Postgres.count(table, filter))
            .await?;
        let count: i64 = get(rows.first().ok_or_else(|| no_rows("count"))?, 0)?;
        Ok(count as u64)
    }

    async fn estimate(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64> {
        let rows = self
            .query_statement(&Dialect::Postgres.estimate(table, filter))
            .await?;
        let line: &str = get(rows.first().ok_or_else(|| no_rows("EXPLAIN"))?, 0)?;
        plan_rows(line)
            .ok_or_else(|| SqlError::Connection(format!("no row estimate in the plan: {line}")))
    }

    async fn apply(&self, statements: &[Statement]) -> Result<Vec<u64>> {
        let mut client = self.client.lock().await;
        let transaction = client.transaction().await.map_err(sql_error)?;
        let mut counts = Vec::with_capacity(statements.len());
        for (index, statement) in statements.iter().enumerate() {
            let count = transaction
                .execute_raw(&statement.sql, params(statement))
                .await
                .map_err(sql_error)?;
            if count == 0 {
                transaction.rollback().await.ok();
                return Err(SqlError::NoRow { statement: index });
            }
            counts.push(count);
        }
        transaction.commit().await.map_err(sql_error)?;
        Ok(counts)
    }

    async fn apply_ddl(&self, statements: &[String]) -> Result<()> {
        let mut client = self.client.lock().await;
        let transaction = client.transaction().await.map_err(sql_error)?;
        let timeout = format!(
            "SET LOCAL lock_timeout = '{}s'",
            super::DDL_LOCK_TIMEOUT.as_secs()
        );
        for statement in std::iter::once(&timeout).chain(statements) {
            if let Err(error) = transaction.execute(statement.as_str(), &[]).await {
                transaction.rollback().await.ok();
                return Err(match error.code() {
                    Some(&SqlState::LOCK_NOT_AVAILABLE) => SqlError::LockTimeout,
                    _ => sql_error(error),
                });
            }
        }
        transaction.commit().await.map_err(sql_error)
    }

    /// Asks the server the way an `ALTER COLUMN … TYPE` does: `EXECUTE`
    /// assigns its parameter to the prepared type with the same assignment
    /// coercion, and fails with `42804` where the change would.
    async fn type_cast(&self, from: &str, to: &str) -> Result<Option<String>> {
        let client = self.client.lock().await;
        let row = client
            .query_one(
                "SELECT format_type($1::text::regtype, -1), format_type($2::text::regtype, -1)",
                &[&from, &to],
            )
            .await
            .map_err(sql_error)?;
        // The server's names, without a modifier, quoted where needed.
        let (from, to): (String, String) = (row.get(0), row.get(1));
        client
            .execute(&format!("PREPARE krust_type_cast ({to}) AS SELECT $1"), &[])
            .await
            .map_err(sql_error)?;
        let assigned = client
            .execute(&format!("EXECUTE krust_type_cast (NULL::{from})"), &[])
            .await;
        client.execute("DEALLOCATE krust_type_cast", &[]).await.ok();
        match assigned {
            Ok(_) => Ok(None),
            Err(error) if error.code() == Some(&SqlState::DATATYPE_MISMATCH) => Ok(Some(to)),
            Err(error) => Err(sql_error(error)),
        }
    }

    async fn cancel(&self) -> Result<()> {
        self.cancel
            .cancel_query(self.tls.clone())
            .await
            .map_err(sql_error)
    }

    async fn ping(&self) -> Result<()> {
        let client = self.client.lock().await;
        if client.is_closed() {
            return Err(SqlError::Connection(
                "the connection to the server is closed".to_owned(),
            ));
        }
        match tokio::time::timeout(super::PING_TIMEOUT, client.simple_query("")).await {
            Ok(result) => result.map(drop).map_err(sql_error),
            Err(_) => Err(super::ping_timed_out()),
        }
    }
}

/// The row estimate of a plan's top node, from the first line of `EXPLAIN`,
/// such as `Seq Scan on t  (cost=0.00..18334.00 rows=1000000 width=4)`.
fn plan_rows(line: &str) -> Option<u64> {
    let rest = &line[line.find(" rows=")? + " rows=".len()..];
    let digits = rest
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

fn no_rows(what: &str) -> SqlError {
    SqlError::Connection(format!("the server returned no row for {what}"))
}

fn params(statement: &Statement) -> impl ExactSizeIterator<Item = BoundParam<'_>> {
    statement.params.iter().map(BoundParam)
}

fn pg_table_kind(relkind: i8) -> TableKind {
    match relkind as u8 {
        b'v' => TableKind::View,
        b'm' => TableKind::MaterializedView,
        b'f' => TableKind::ForeignTable,
        _ => TableKind::Table,
    }
}

/// For a column `a` with the default `d`: what kind of generated column it is,
/// and whether the server numbers it whatever an insert says. Postgres 11 and
/// older have no `attgenerated`, so it goes through `to_jsonb`, only for a
/// column with a default expression, which is how the catalog stores a
/// generated column.
const PG_GENERATED: &str = "CASE WHEN d.adbin IS NOT NULL THEN to_jsonb(a) ->> 'attgenerated' END,
                        a.attidentity = 'a'";

fn pg_column_info(row: &Row, offset: usize) -> Result<ColumnInfo> {
    let expression: Option<String> = get(row, offset + 5)?;
    let kind: Option<String> = get(row, offset + 8)?;
    let default = match (get(row, offset + 7)?, expression, kind.as_deref()) {
        (true, ..) => Some(ColumnDefault::AutoIncrement),
        (false, Some(expression), Some(kind @ ("s" | "v"))) => Some(ColumnDefault::Generated {
            expression,
            stored: kind == "s",
        }),
        (false, expression, _) => expression.map(ColumnDefault::Expression),
    };
    let always: bool = get(row, offset + 9)?;
    let generated = always || matches!(default, Some(ColumnDefault::Generated { .. }));
    Ok(ColumnInfo {
        column: Column {
            name: get(row, offset)?,
            db_type: get(row, offset + 1)?,
            kind: text::catalog_kind(get(row, offset + 2)?, get(row, offset + 3)?),
        },
        nullable: get(row, offset + 4)?,
        default,
        comment: get(row, offset + 6)?,
        collation: None,
        on_update: None,
        attributes: Vec::new(),
        check: None,
        generated,
    })
}

/// The foreign keys that `condition` on `pg_constraint c` picks, with the
/// table that holds each one first. A key that a partition inherits from its
/// parent table is left out.
fn foreign_keys_sql(condition: &str) -> String {
    format!(
        "SELECT ln.nspname::text, lc.relname::text, c.conname::text,
                ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord)
                      JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum
                      ORDER BY k.ord),
                fn.nspname::text, fc.relname::text,
                ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY AS k(attnum, ord)
                      JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum
                      ORDER BY k.ord),
                c.confdeltype, c.confupdtype, c.confmatchtype = 'f', c.condeferrable,
                c.condeferred,
                ARRAY(SELECT a.attname::text FROM jsonb_array_elements_text(
                          -- Absent before Postgres 15.
                          COALESCE(NULLIF(to_jsonb(c)->'confdelsetcols', 'null'), '[]')
                      ) WITH ORDINALITY AS k(attnum, ord)
                      JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum::int
                      ORDER BY k.ord),
                obj_description(c.oid, 'pg_constraint')
         FROM pg_constraint c
         JOIN pg_class lc ON lc.oid = c.conrelid
         JOIN pg_namespace ln ON ln.oid = lc.relnamespace
         JOIN pg_class fc ON fc.oid = c.confrelid
         JOIN pg_namespace fn ON fn.oid = fc.relnamespace
         WHERE {condition} AND c.contype = 'f' AND c.conparentid = 0
         ORDER BY ln.nspname, lc.relname, c.conname"
    )
}

/// One row of [`foreign_keys_sql`], from the constraint name at `offset` on.
fn pg_foreign_key(row: &Row, offset: usize) -> Result<ForeignKey> {
    let columns: Vec<String> = get(row, offset + 1)?;
    let referenced: Vec<String> = get(row, offset + 4)?;
    Ok(ForeignKey {
        name: get(row, offset)?,
        columns: columns
            .into_iter()
            .zip(referenced)
            .map(|(column, referenced_column)| ForeignKeyColumn {
                column,
                referenced_column,
            })
            .collect(),
        referenced_table: TableRef::new(
            get::<String>(row, offset + 2)?,
            get::<String>(row, offset + 3)?,
        ),
        on_delete: pg_action(get(row, offset + 5)?)?,
        on_update: pg_action(get(row, offset + 6)?)?,
        options: KeyOptions {
            match_full: get(row, offset + 7)?,
            deferrable: match (get(row, offset + 8)?, get(row, offset + 9)?) {
                (false, _) => Deferrable::No,
                (true, false) => Deferrable::Immediate,
                (true, true) => Deferrable::Deferred,
            },
            delete_columns: get(row, offset + 10)?,
            comment: get(row, offset + 11)?,
        },
    })
}

/// A rule from `pg_constraint.confdeltype` or `confupdtype`.
fn pg_action(code: i8) -> Result<ReferentialAction> {
    Ok(match code as u8 {
        b'a' => ReferentialAction::NoAction,
        b'r' => ReferentialAction::Restrict,
        b'c' => ReferentialAction::Cascade,
        b'n' => ReferentialAction::SetNull,
        b'd' => ReferentialAction::SetDefault,
        other => {
            return Err(SqlError::Connection(format!(
                "unknown foreign key rule {:?}",
                other as char
            )));
        }
    })
}

fn get<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T> {
    row.try_get(index).map_err(sql_error)
}

/// Errors with which the server ends the session: an administrator's
/// `pg_terminate_backend`, a shutdown or crash, a dropped database, and the
/// idle timeouts. The connection is gone after them, so they are connection
/// errors, which lets a reconnecting session open a new one.
const SESSION_ENDED: [SqlState; 6] = [
    SqlState::ADMIN_SHUTDOWN,
    SqlState::CRASH_SHUTDOWN,
    SqlState::CANNOT_CONNECT_NOW,
    SqlState::DATABASE_DROPPED,
    SqlState::IDLE_SESSION_TIMEOUT,
    SqlState::IDLE_IN_TRANSACTION_SESSION_TIMEOUT,
];

fn sql_error(error: tokio_postgres::Error) -> SqlError {
    let Some(db) = error.as_db_error() else {
        return super::tls::connection_error(&error);
    };
    if *db.code() == SqlState::QUERY_CANCELED {
        return SqlError::Canceled;
    }
    if SESSION_ENDED.contains(db.code()) {
        return SqlError::Connection(db.message().to_owned());
    }
    SqlError::Server(ServerError {
        code: db.code().code().to_owned(),
        message: db.message().to_owned(),
        detail: db.detail().map(str::to_owned),
        hint: db.hint().map(str::to_owned),
        position: match db.position() {
            Some(ErrorPosition::Original(position)) => Some(*position),
            _ => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::plan_rows;

    #[test]
    fn the_row_estimate_comes_from_the_top_plan_node() {
        assert_eq!(
            plan_rows("Seq Scan on big_table  (cost=0.00..18334.00 rows=1000000 width=4)"),
            Some(1_000_000)
        );
        assert_eq!(
            plan_rows("Gather  (cost=1000.00..15554.33 rows=250000 width=4)"),
            Some(250_000)
        );
        assert_eq!(
            plan_rows("Result  (cost=0.00..0.01 rows=1 width=4)"),
            Some(1)
        );
        assert_eq!(plan_rows("no estimate here"), None);
    }
}
