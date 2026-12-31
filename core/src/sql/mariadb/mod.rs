//! The MariaDB driver, over mysql_async. It also speaks to MySQL.
//!
//! [`SqlDriver::execute`] runs the user's SQL through the text protocol, which
//! returns every value as the server's text. A statement with parameters goes
//! through the binary protocol, which returns numbers and dates in binary, so
//! [`Dialect::browse`] reads each column as `CAST(x AS CHAR)`: the server
//! prints the value, and the text matches the text protocol's.

mod text;

use std::{collections::HashMap, io, net::SocketAddr, time::Duration};

use async_trait::async_trait;
use mysql_async::{
    Conn, DriverError, IoError, Opts, OptsBuilder, Params, Row, SslOpts, TxOpts, Value,
    prelude::{FromValue, Queryable},
};
use tokio::sync::Mutex;

use super::{
    Browse, ColumnDefault, ColumnInfo, Dialect, ForeignKey, ForeignKeyColumn, IndexInfo,
    KeyOptions, Outcome, Param, ReferencingKey, ReferentialAction, Result, ServerError, SqlDriver,
    SqlError, Statement, TableDetails, TableInfo, TableKind, TableRef,
    dialect::is_mariadb_float,
    query::{CatalogKey, CatalogTable},
    tls::{connection_error, trusted_roots},
};
use crate::model::{BYTES_PREVIEW_LEN, Column, Filter, ResultSet, Secret, SqlConfig, TlsMode};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Error numbers of a statement that a `KILL QUERY` or a time limit stopped:
/// `ER_QUERY_INTERRUPTED`, MariaDB's `max_statement_time`, and MySQL's
/// `max_execution_time`.
const CANCELED: [u16; 3] = [1317, 1969, 3024];

/// `ER_LOCK_WAIT_TIMEOUT`: a statement waited `lock_wait_timeout` for a
/// metadata lock, or `innodb_lock_wait_timeout` for a row lock.
const LOCK_WAIT_TIMEOUT: u16 = 1205;

pub struct MariaDbDriver {
    /// Held for the length of each call, so a transaction in [`apply`] owns
    /// the session until it ends.
    ///
    /// [`apply`]: SqlDriver::apply
    conn: Mutex<Conn>,
    /// The server's id for this session, which `KILL QUERY` names.
    id: u32,
    /// How [`SqlDriver::cancel`] opens its second connection.
    opts: Opts,
}

impl MariaDbDriver {
    /// Connects to `config.host` on `config.port`.
    ///
    /// Run this on the core tokio runtime ([`crate::spawn`]).
    pub async fn connect(config: &SqlConfig, password: Option<&Secret>) -> Result<Self> {
        Self::connect_via(config, password, None).await
    }

    /// Connects to MariaDB or MySQL, dialing `tunnel_addr` when an SSH tunnel
    /// is in use.
    pub(crate) async fn connect_via(
        config: &SqlConfig,
        password: Option<&Secret>,
        tunnel_addr: Option<SocketAddr>,
    ) -> Result<Self> {
        let (dial_host, dial_port) = match tunnel_addr {
            Some(addr) => (addr.ip().to_string(), addr.port()),
            None => (config.host.clone(), config.port),
        };
        let plain = OptsBuilder::default()
            .ip_or_hostname(dial_host)
            .tcp_port(dial_port)
            .user(Some(config.user.clone()))
            .pass(password.map(|password| password.expose().to_owned()))
            .db_name(config.database.clone())
            // An update counts the rows it matched, as on Postgres, not only
            // the rows whose values changed.
            .client_found_rows(true)
            // Stay on TCP: the server's socket is not this machine's.
            .prefer_socket(false);
        let tls = match config.tls {
            // The trusted roots only; mysql_async checks the chain and the
            // host name.
            TlsMode::VerifyFull => SslOpts::default()
                .with_root_certs(
                    trusted_roots(config.ca_file.as_deref())?
                        .into_iter()
                        .map(|cert| cert.to_vec().into())
                        .collect(),
                )
                .with_disable_built_in_roots(true),
            // Encrypt, but accept any certificate, as `libpq` does in
            // `prefer` and `require` mode.
            TlsMode::Disable | TlsMode::Prefer | TlsMode::Require => SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true),
        };
        let encrypted = Opts::from(plain.clone().ssl_opts(tls));
        let (conn, opts) = match config.tls {
            TlsMode::Disable => open(Opts::from(plain)).await,
            TlsMode::Require | TlsMode::VerifyFull => open(encrypted).await,
            TlsMode::Prefer => match open(encrypted).await {
                Err(mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer)) => {
                    open(Opts::from(plain)).await
                }
                other => other,
            },
        }
        .map_err(sql_error)?;
        Ok(Self {
            id: conn.id(),
            conn: Mutex::new(conn),
            opts,
        })
    }

    /// Runs a catalog query and returns its rows.
    async fn catalog(&self, sql: &str, params: &[&str]) -> Result<Vec<Row>> {
        let params = match params {
            [] => Params::Empty,
            params => Params::Positional(params.iter().map(|param| Value::from(*param)).collect()),
        };
        let mut conn = self.conn.lock().await;
        conn.exec(sql, params).await.map_err(sql_error)
    }

    /// The checks that are part of a column of `table`, by the column's name.
    /// `information_schema.check_constraints` names such a check after its
    /// column, but keeps the old name when the column is renamed. A user who
    /// may not see the definition cannot change it either.
    async fn column_checks(&self, table: &TableRef) -> Result<Vec<(String, String)>> {
        let sql = format!("SHOW CREATE TABLE {}", Dialect::MariaDb.quote_table(table));
        let mut conn = self.conn.lock().await;
        let row: Option<Row> = match conn.query_first(sql).await {
            Err(mysql_async::Error::Server(_)) => None,
            row => row.map_err(sql_error)?,
        };
        let create: Option<String> = row.map(|row| get(&row, 1)).transpose()?;
        Ok(create
            .as_deref()
            .map(text::column_checks)
            .unwrap_or_default())
    }

    /// The foreign keys whose key columns `columns` picks in
    /// `information_schema.key_column_usage` and whose rules `rules` picks in
    /// `referential_constraints`, by table and constraint name. Each filter
    /// names the schema and the table, so the server opens only the tables
    /// it must.
    async fn foreign_keys(
        &self,
        columns: &str,
        rules: &str,
        params: &[&str],
    ) -> Result<Vec<ReferencingKey>> {
        let mut actions = HashMap::new();
        let rule_rows = self
            .catalog(
                &format!(
                    "SELECT constraint_schema, table_name, constraint_name, delete_rule, update_rule
                     FROM information_schema.referential_constraints WHERE {rules}"
                ),
                params,
            )
            .await?;
        for row in &rule_rows {
            let at: (String, String, String) = (get(row, 0)?, get(row, 1)?, get(row, 2)?);
            let on_delete = mariadb_action(&get::<String>(row, 3)?)?;
            let on_update = mariadb_action(&get::<String>(row, 4)?)?;
            actions.insert(at, (on_delete, on_update));
        }
        let key_rows = self
            .catalog(
                &format!(
                    "SELECT table_schema, table_name, constraint_name, column_name,
                            referenced_table_schema, referenced_table_name, referenced_column_name
                     FROM information_schema.key_column_usage
                     WHERE {columns} AND referenced_table_name IS NOT NULL
                     ORDER BY table_schema, table_name, constraint_name, ordinal_position"
                ),
                params,
            )
            .await?;
        let mut keys: Vec<ReferencingKey> = Vec::new();
        for row in &key_rows {
            let table = TableRef::new(get::<String>(row, 0)?, get::<String>(row, 1)?);
            let name: String = get(row, 2)?;
            let column = ForeignKeyColumn {
                column: get(row, 3)?,
                referenced_column: get(row, 6)?,
            };
            match keys.last_mut() {
                Some(last) if last.table == table && last.key.name == name => {
                    last.key.columns.push(column);
                }
                _ => {
                    let at = (table.schema.clone(), table.name.clone(), name.clone());
                    let (on_delete, on_update) = actions.get(&at).copied().unwrap_or_default();
                    keys.push(ReferencingKey {
                        table,
                        key: ForeignKey {
                            name,
                            columns: vec![column],
                            referenced_table: TableRef::new(
                                get::<String>(row, 4)?,
                                get::<String>(row, 5)?,
                            ),
                            on_delete,
                            on_update,
                            options: KeyOptions::default(),
                        },
                    });
                }
            }
        }
        Ok(keys)
    }

    /// Runs a statement that krust built and returns its rows. MariaDB turns
    /// a value that does not fit the column type into a warning and goes on,
    /// so `id = 'abc'` would read the rows where `id` is 0. A warning on a
    /// statement with parameters fails the call instead.
    async fn statement_rows(&self, statement: &Statement) -> Result<Vec<Row>> {
        let mut conn = self.conn.lock().await;
        if statement.params.is_empty() {
            // One round trip instead of a prepare and an execute.
            return conn.query(statement.sql.as_str()).await.map_err(sql_error);
        }
        let rows = conn
            .exec(statement.sql.as_str(), params(statement))
            .await
            .map_err(sql_error)?;
        let warnings = conn.get_warnings();
        refuse_warnings(&mut *conn, warnings).await?;
        Ok(rows)
    }
}

/// Opens one connection, or gives up after [`CONNECT_TIMEOUT`].
async fn open(opts: Opts) -> mysql_async::Result<(Conn, Opts)> {
    match tokio::time::timeout(CONNECT_TIMEOUT, Conn::new(opts.clone())).await {
        Ok(conn) => Ok((conn?, opts)),
        Err(_) => Err(mysql_async::Error::Io(IoError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "the server did not answer within {} s",
                CONNECT_TIMEOUT.as_secs()
            ),
        )))),
    }
}

/// Fails with the first warning of the last statement, unless every one of
/// its `warnings` is a note.
async fn refuse_warnings(conn: &mut impl Queryable, warnings: u16) -> Result<()> {
    if warnings == 0 {
        return Ok(());
    }
    let listed: Vec<(String, u16, String)> =
        conn.query("SHOW WARNINGS").await.map_err(sql_error)?;
    match listed.into_iter().find(|(level, ..)| level != "Note") {
        Some((_, code, message)) => Err(SqlError::Server(ServerError {
            code: code.to_string(),
            message,
            detail: None,
            hint: None,
            position: None,
        })),
        None => Ok(()),
    }
}

#[async_trait]
impl SqlDriver for MariaDbDriver {
    fn dialect(&self) -> Dialect {
        Dialect::MariaDb
    }

    async fn databases(&self) -> Result<Vec<String>> {
        self.schemas().await
    }

    async fn current_database(&self) -> Result<Option<String>> {
        let mut conn = self.conn.lock().await;
        // Text protocol avoids MariaDB binding `DATABASE()` at `PREPARE` time.
        let db: Option<Option<String>> = conn
            .query_first("SELECT DATABASE()")
            .await
            .map_err(sql_error)?;
        Ok(db.flatten())
    }

    async fn use_schema(&self, schema: &str) -> Result<()> {
        let sql = format!("USE {}", Dialect::MariaDb.quote_ident(schema));
        let mut conn = self.conn.lock().await;
        conn.query_drop(&sql).await.map_err(sql_error)
    }

    async fn schemas(&self) -> Result<Vec<String>> {
        let rows = self
            .catalog(
                "SELECT schema_name FROM information_schema.schemata
                 WHERE schema_name NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
                 ORDER BY schema_name",
                &[],
            )
            .await?;
        rows.iter().map(|row| get(row, 0)).collect()
    }

    async fn tables(&self, schema: &str) -> Result<Vec<TableInfo>> {
        let rows = self
            .catalog(
                "SELECT table_name, table_type = 'VIEW' FROM information_schema.tables
                 WHERE table_schema = ? AND table_type <> 'TEMPORARY'
                 ORDER BY table_name",
                &[schema],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(TableInfo {
                    name: get(row, 0)?,
                    kind: if get(row, 1)? {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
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
        let mut tables = Vec::new();
        for chunk in schemas.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let params: Vec<&str> = chunk.iter().map(String::as_str).collect();
            let table_sql = format!(
                "SELECT table_schema, table_name, table_type = 'VIEW', table_collation
                 FROM information_schema.tables
                 WHERE table_schema IN ({placeholders}) AND table_type <> 'TEMPORARY'
                 ORDER BY table_schema, table_name"
            );
            for row in &self.catalog(&table_sql, &params).await? {
                tables.push((
                    CatalogTable {
                        schema: get(row, 0)?,
                        name: get(row, 1)?,
                        kind: if get(row, 2)? {
                            TableKind::View
                        } else {
                            TableKind::Table
                        },
                        columns: Vec::new(),
                        keys: Vec::new(),
                    },
                    get::<Option<String>>(row, 3)?,
                ));
            }
        }
        tables.sort_by(|(left, _), (right, _)| {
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
            .map(|(i, (table, _))| ((table.schema.clone(), table.name.clone()), i))
            .collect();

        for chunk in schemas.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let params: Vec<&str> = chunk.iter().map(String::as_str).collect();
            let col_sql = format!(
                "SELECT table_schema, table_name, {COLUMNS}
                 FROM information_schema.columns
                 WHERE table_schema IN ({placeholders})
                 ORDER BY table_schema, table_name, ordinal_position"
            );
            for row in &self.catalog(&col_sql, &params).await? {
                let schema: String = get(row, 0)?;
                let name: String = get(row, 1)?;
                if let Some(&table_index) = index.get(&(schema, name)) {
                    let (table, collation) = &mut tables[table_index];
                    let info = mariadb_column_info(row, 2, collation.as_deref())?;
                    table.columns.push(info);
                }
            }
            let key_sql = format!(
                "SELECT table_schema, table_name, index_name, column_name, sub_part IS NULL
                 FROM information_schema.statistics
                 WHERE table_schema IN ({placeholders}) AND non_unique = 0
                 ORDER BY table_schema, table_name, index_name <> 'PRIMARY', index_name,
                          seq_in_index"
            );
            let mut keys: Vec<(usize, String, bool, Vec<String>)> = Vec::new();
            for row in &self.catalog(&key_sql, &params).await? {
                let Some(&at) = index.get(&(get(row, 0)?, get(row, 1)?)) else {
                    continue;
                };
                let name: String = get(row, 2)?;
                // MySQL leaves the column empty for a functional key part.
                let column: Option<String> = get(row, 3)?;
                // A foreign key cannot point at an index over a prefix.
                let whole = column.is_some() && get(row, 4)?;
                let column = column.unwrap_or_default();
                match keys.last_mut() {
                    Some((table, last, all, columns)) if *table == at && *last == name => {
                        *all &= whole;
                        columns.push(column);
                    }
                    _ => keys.push((at, name, whole, vec![column])),
                }
            }
            for (at, name, whole, columns) in keys {
                if whole {
                    tables[at].0.keys.push(CatalogKey {
                        columns,
                        primary: name == "PRIMARY",
                    });
                }
            }
        }
        Ok(tables.into_iter().map(|(table, _)| table).collect())
    }

    async fn describe(&self, table: &TableRef) -> Result<TableDetails> {
        let at = [table.schema.as_str(), table.name.as_str()];
        let relation = self
            .catalog(
                "SELECT IF(table_type = 'VIEW', NULL, table_rows), table_collation,
                        table_type = 'VIEW'
                 FROM information_schema.tables
                 WHERE table_schema = ? AND table_name = ?",
                &at,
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
        let estimated_rows = get(relation, 0)?;
        let table_collation: Option<String> = get(relation, 1)?;

        let is_view: bool = get(relation, 2)?;

        let mut columns: Vec<ColumnInfo> = self
            .catalog(
                &format!(
                    "SELECT {COLUMNS} FROM information_schema.columns
                     WHERE table_schema = ? AND table_name = ?
                     ORDER BY ordinal_position"
                ),
                &at,
            )
            .await?
            .iter()
            .map(|row| mariadb_column_info(row, 0, table_collation.as_deref()))
            .collect::<Result<_>>()?;
        if !is_view {
            for (name, check) in self.column_checks(table).await? {
                if let Some(info) = columns.iter_mut().find(|info| info.column.name == name) {
                    info.check = Some(check);
                }
            }
        }

        let mut indexes: Vec<IndexInfo> = Vec::new();
        let keys = self
            .catalog(
                "SELECT index_name, non_unique = 0, column_name FROM information_schema.statistics
                 WHERE table_schema = ? AND table_name = ?
                 ORDER BY index_name, seq_in_index",
                &at,
            )
            .await?;
        for row in &keys {
            let name: String = get(row, 0)?;
            // MySQL leaves the column empty for a functional key part.
            let column: Option<String> = get(row, 2)?;
            let column = column.unwrap_or_default();
            match indexes.last_mut() {
                Some(index) if index.name == name => index.columns.push(column),
                _ => {
                    let unique = get(row, 1)?;
                    indexes.push(IndexInfo {
                        primary: name == "PRIMARY",
                        unique,
                        // A unique index is the table's `UNIQUE` constraint.
                        constraint: unique,
                        name,
                        columns: vec![column],
                    });
                }
            }
        }
        let primary_key = indexes
            .iter()
            .find(|index| index.primary)
            .map(|index| index.columns.clone())
            .unwrap_or_default();

        let foreign_keys = self
            .foreign_keys(
                "table_schema = ? AND table_name = ?",
                "constraint_schema = ? AND table_name = ?",
                &at,
            )
            .await?
            .into_iter()
            .map(|referencing| referencing.key)
            .collect();

        Ok(TableDetails {
            columns,
            primary_key,
            foreign_keys,
            indexes,
            estimated_rows,
            kind: if is_view {
                TableKind::View
            } else {
                TableKind::Table
            },
        })
    }

    async fn referenced_by(&self, table: &TableRef) -> Result<Vec<ReferencingKey>> {
        let keys = self
            .foreign_keys(
                "referenced_table_schema = ? AND referenced_table_name = ?",
                "unique_constraint_schema = ? AND referenced_table_name = ?",
                &[table.schema.as_str(), table.name.as_str()],
            )
            .await?;
        Ok(keys
            .into_iter()
            .filter(|referencing| referencing.table != *table)
            .collect())
    }

    async fn execute(&self, sql: &str) -> Result<Vec<Outcome>> {
        let mut conn = self.conn.lock().await;
        let mut result = conn.query_iter(sql).await.map_err(sql_error)?;
        let mut outcomes = Vec::new();
        // One pass per statement. A statement without a result set has no
        // columns, and its affected rows are known before its rows are read.
        while let Some(meta) = result.columns() {
            if meta.is_empty() {
                outcomes.push(Outcome::Affected(result.affected_rows()));
                result.collect::<Row>().await.map_err(sql_error)?;
                continue;
            }
            let columns: Vec<Column> = meta.iter().map(text::statement_column).collect();
            let rows: Vec<Row> = result.collect().await.map_err(sql_error)?;
            outcomes.push(Outcome::Rows(result_set(columns, rows, BYTES_PREVIEW_LEN)));
        }
        // A later statement that failed left its error behind.
        result.drop_result().await.map_err(sql_error)?;
        Ok(outcomes)
    }

    async fn browse(&self, browse: &Browse) -> Result<ResultSet> {
        let rows = self
            .statement_rows(&Dialect::MariaDb.browse(browse))
            .await?;
        let mut set = result_set(browse.columns.clone(), rows, browse.keep_bytes);
        for (index, column) in browse.columns.iter().enumerate() {
            if is_mariadb_float(column) {
                for row in 0..set.len() {
                    text::shorten_float(set.cell_mut(row, index));
                }
            }
        }
        Ok(set)
    }

    async fn count(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64> {
        let rows = self
            .statement_rows(&Dialect::MariaDb.count(table, filter))
            .await?;
        get(rows.first().ok_or_else(|| no_rows("count"))?, 0)
    }

    async fn estimate(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64> {
        let rows = self
            .statement_rows(&Dialect::MariaDb.estimate(table, filter))
            .await?;
        let plan = rows.first().ok_or_else(|| no_rows("EXPLAIN"))?;
        let column = |name: &str| {
            plan.columns_ref()
                .iter()
                .position(|column| column.name_str() == name)
        };
        // `rows` is the rows the server expects to read, and NULL when the
        // filter can match nothing. MySQL adds `filtered`, the percent of
        // them it expects to keep; MariaDB shows it only in `EXPLAIN
        // EXTENDED`.
        let read: Option<u64> = match column("rows") {
            Some(index) => get(plan, index)?,
            None => return Err(no_rows("the plan's row estimate")),
        };
        let kept: Option<f64> = match column("filtered") {
            Some(index) => get(plan, index)?,
            None => None,
        };
        let read = read.unwrap_or(0);
        Ok(kept.map_or(read, |percent| {
            (read as f64 * percent / 100.).round() as u64
        }))
    }

    async fn apply(&self, statements: &[Statement]) -> Result<Vec<u64>> {
        let mut conn = self.conn.lock().await;
        let mut transaction = conn
            .start_transaction(TxOpts::default())
            .await
            .map_err(sql_error)?;
        let mut counts = Vec::with_capacity(statements.len());
        for (index, statement) in statements.iter().enumerate() {
            let result = match transaction
                .exec_iter(statement.sql.as_str(), params(statement))
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    transaction.rollback().await.ok();
                    return Err(sql_error(error));
                }
            };
            // With `client_found_rows`, an update counts the rows it matched.
            let (count, warnings) = (result.affected_rows(), result.warnings());
            let checked = match result.drop_result().await {
                Ok(()) => match refuse_warnings(&mut transaction, warnings).await {
                    Ok(()) if count == 0 => Err(SqlError::NoRow { statement: index }),
                    checked => checked,
                },
                Err(error) => Err(sql_error(error)),
            };
            if let Err(error) = checked {
                transaction.rollback().await.ok();
                return Err(error);
            }
            counts.push(count);
        }
        transaction.commit().await.map_err(sql_error)?;
        Ok(counts)
    }

    /// Sets the session's `lock_wait_timeout` for the changes, and puts the
    /// session's own value back after them.
    async fn apply_ddl(&self, statements: &[String]) -> Result<()> {
        let mut conn = self.conn.lock().await;
        let before: Option<u64> = conn
            .query_first("SELECT @@SESSION.lock_wait_timeout")
            .await
            .map_err(sql_error)?;
        conn.query_drop(format!(
            "SET SESSION lock_wait_timeout = {}",
            super::DDL_LOCK_TIMEOUT.as_secs()
        ))
        .await
        .map_err(sql_error)?;
        let mut ran = Ok(());
        for statement in statements {
            if let Err(error) = conn.exec_drop(statement.as_str(), ()).await {
                ran = Err(match error {
                    mysql_async::Error::Server(error) if error.code == LOCK_WAIT_TIMEOUT => {
                        SqlError::LockTimeout
                    }
                    error => sql_error(error),
                });
                break;
            }
        }
        let restored = match before {
            Some(before) => conn
                .query_drop(format!("SET SESSION lock_wait_timeout = {before}"))
                .await
                .map_err(sql_error),
            None => Ok(()),
        };
        ran.and(restored)
    }

    async fn cancel(&self) -> Result<()> {
        let (mut killer, _) = open(self.opts.clone()).await.map_err(sql_error)?;
        killer
            .query_drop(format!("KILL QUERY {}", self.id))
            .await
            .map_err(sql_error)?;
        killer.disconnect().await.map_err(sql_error)
    }

    async fn ping(&self) -> Result<()> {
        let mut conn = self.conn.lock().await;
        match tokio::time::timeout(super::PING_TIMEOUT, conn.ping()).await {
            Ok(result) => result.map_err(sql_error),
            Err(_) => Err(super::ping_timed_out()),
        }
    }
}

fn result_set(columns: Vec<Column>, rows: Vec<Row>, keep_bytes: usize) -> ResultSet {
    let kinds: Vec<_> = columns.iter().map(|column| column.kind).collect();
    let mut set = ResultSet::new(columns);
    for row in rows {
        set.push_row(
            kinds
                .iter()
                .zip(row.unwrap())
                .map(|(kind, value)| text::cell(*kind, value, keep_bytes)),
        );
    }
    set
}

/// The parameters of a built statement.
fn params(statement: &Statement) -> Params {
    if statement.params.is_empty() {
        return Params::Empty;
    }
    Params::Positional(
        statement
            .params
            .iter()
            .map(|param| match param {
                Param::Text(text) => Value::from(text.as_str()),
                Param::Bytes(bytes) => Value::Bytes(bytes.clone()),
            })
            .collect(),
    )
}

/// The columns of `information_schema.columns` that [`mariadb_column_info`]
/// reads.
const COLUMNS: &str = "column_name, column_type, data_type, is_nullable = 'YES',
                       column_default, column_comment, extra, collation_name,
                       generation_expression";

/// A row of [`COLUMNS`] from `offset` on, in a table whose default collation
/// is `table_collation`.
fn mariadb_column_info(
    row: &Row,
    offset: usize,
    table_collation: Option<&str>,
) -> Result<ColumnInfo> {
    let data_type: String = get(row, offset + 2)?;
    // `extra` lists attributes, such as `auto_increment, INVISIBLE`.
    let extra: String = get::<Option<String>>(row, offset + 6)?.unwrap_or_default();
    let mut attributes: Vec<String> = Vec::new();
    let (mut auto_increment, mut on_update) = (false, None);
    for attribute in extra.split(", ").filter(|attribute| !attribute.is_empty()) {
        match attribute.to_ascii_lowercase().as_str() {
            "auto_increment" => auto_increment = true,
            // The expression is a column of its own.
            "stored generated" | "virtual generated" => {}
            lower if lower.starts_with("on update ") => {
                on_update = Some(attribute["on update ".len()..].trim().to_owned());
            }
            _ => attributes.push(attribute.to_owned()),
        }
    }
    // A nullable column without a default reports the default `NULL`; a
    // string default comes quoted, as `'new'`.
    let default: Option<String> = get(row, offset + 4)?;
    let expression: Option<String> = get(row, offset + 8)?;
    let default = match expression.filter(|expression| !expression.is_empty()) {
        Some(expression) => Some(ColumnDefault::Generated {
            expression,
            stored: extra.starts_with("STORED"),
        }),
        None if auto_increment => Some(ColumnDefault::AutoIncrement),
        None => default
            .filter(|default| default != "NULL")
            .map(ColumnDefault::Expression),
    };
    let generated = matches!(default, Some(ColumnDefault::Generated { .. }));
    let comment: Option<String> = get(row, offset + 5)?;
    let collation: Option<String> = get(row, offset + 7)?;
    Ok(ColumnInfo {
        column: Column {
            name: get(row, offset)?,
            db_type: get(row, offset + 1)?,
            kind: text::catalog_kind(&data_type),
        },
        nullable: get(row, offset + 3)?,
        default,
        comment: comment.filter(|comment| !comment.is_empty()),
        collation: collation.filter(|collation| Some(collation.as_str()) != table_collation),
        on_update,
        attributes,
        check: None,
        generated,
    })
}

/// A rule from `delete_rule` or `update_rule` of
/// `information_schema.referential_constraints`.
fn mariadb_action(rule: &str) -> Result<ReferentialAction> {
    Ok(match rule {
        "NO ACTION" => ReferentialAction::NoAction,
        "RESTRICT" => ReferentialAction::Restrict,
        "CASCADE" => ReferentialAction::Cascade,
        "SET NULL" => ReferentialAction::SetNull,
        "SET DEFAULT" => ReferentialAction::SetDefault,
        other => {
            return Err(SqlError::Connection(format!(
                "unknown foreign key rule {other:?}"
            )));
        }
    })
}

fn get<T: FromValue>(row: &Row, index: usize) -> Result<T> {
    match row.get_opt(index) {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(SqlError::Connection(format!(
            "unexpected value in column {index}: {error}"
        ))),
        None => Err(SqlError::Connection(format!("no column {index}"))),
    }
}

fn no_rows(what: &str) -> SqlError {
    SqlError::Connection(format!("the server returned no row for {what}"))
}

fn sql_error(error: mysql_async::Error) -> SqlError {
    match error {
        mysql_async::Error::Server(error) if CANCELED.contains(&error.code) => SqlError::Canceled,
        // MariaDB's error number, such as 1062 for a duplicate key, says
        // more than its SQLSTATE, which is HY000 for most errors.
        mysql_async::Error::Server(error) => SqlError::Server(ServerError {
            code: error.code.to_string(),
            message: error.message,
            detail: None,
            hint: None,
            position: None,
        }),
        mysql_async::Error::Io(IoError::Io(error)) => connection_error(&error),
        mysql_async::Error::Driver(error) => SqlError::Connection(error.to_string()),
        other => SqlError::Connection(other.to_string()),
    }
}
