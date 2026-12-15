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
    Browse, ColumnInfo, Dialect, ForeignKey, IndexInfo, Outcome, Result, ServerError, SqlDriver,
    SqlError, Statement, TableDetails, TableInfo, TableKind, TableRef,
    query::CatalogTable,
    tls::{connection_error, trusted_roots},
};
use crate::model::{Column, Filter, ResultSet, Secret, SqlConfig, TlsMode};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Error numbers of a statement that a `KILL QUERY` or a time limit stopped:
/// `ER_QUERY_INTERRUPTED`, MariaDB's `max_statement_time`, and MySQL's
/// `max_execution_time`.
const CANCELED: [u16; 3] = [1317, 1969, 3024];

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
                "SELECT table_schema, table_name, table_type = 'VIEW'
                 FROM information_schema.tables
                 WHERE table_schema IN ({placeholders}) AND table_type <> 'TEMPORARY'
                 ORDER BY table_schema, table_name"
            );
            for row in &self.catalog(&table_sql, &params).await? {
                tables.push(CatalogTable {
                    schema: get(row, 0)?,
                    name: get(row, 1)?,
                    kind: if get(row, 2)? {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
                    columns: Vec::new(),
                });
            }
        }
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

        for chunk in schemas.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let params: Vec<&str> = chunk.iter().map(String::as_str).collect();
            let col_sql = format!(
                "SELECT table_schema, table_name,
                        column_name, column_type, data_type, is_nullable = 'YES',
                        column_default, column_comment, extra LIKE '%auto_increment%'
                 FROM information_schema.columns
                 WHERE table_schema IN ({placeholders})
                 ORDER BY table_schema, table_name, ordinal_position"
            );
            for row in &self.catalog(&col_sql, &params).await? {
                let schema: String = get(row, 0)?;
                let name: String = get(row, 1)?;
                if let Some(&table_index) = index.get(&(schema, name)) {
                    tables[table_index]
                        .columns
                        .push(mariadb_column_info(row, 2)?);
                }
            }
        }
        Ok(tables)
    }

    async fn describe(&self, table: &TableRef) -> Result<TableDetails> {
        let at = [table.schema.as_str(), table.name.as_str()];
        let relation = self
            .catalog(
                "SELECT IF(table_type = 'VIEW', NULL, table_rows) FROM information_schema.tables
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
            });
        };
        let estimated_rows = get(relation, 0)?;

        let columns = self
            .catalog(
                "SELECT column_name, column_type, data_type, is_nullable = 'YES',
                        column_default, column_comment, extra LIKE '%auto_increment%'
                 FROM information_schema.columns
                 WHERE table_schema = ? AND table_name = ?
                 ORDER BY ordinal_position",
                &at,
            )
            .await?
            .iter()
            .map(|row| mariadb_column_info(row, 0))
            .collect::<Result<_>>()?;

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
                _ => indexes.push(IndexInfo {
                    primary: name == "PRIMARY",
                    unique: get(row, 1)?,
                    name,
                    columns: vec![column],
                }),
            }
        }
        let primary_key = indexes
            .iter()
            .find(|index| index.primary)
            .map(|index| index.columns.clone())
            .unwrap_or_default();

        let foreign_keys = self
            .catalog(
                "SELECT column_name, referenced_table_schema, referenced_table_name,
                        referenced_column_name
                 FROM information_schema.key_column_usage
                 WHERE table_schema = ? AND table_name = ?
                   AND referenced_table_schema IS NOT NULL
                   AND referenced_table_name IS NOT NULL
                   AND referenced_column_name IS NOT NULL
                 ORDER BY constraint_name, ordinal_position",
                &at,
            )
            .await?
            .iter()
            .map(|row| {
                Ok(ForeignKey {
                    column: get(row, 0)?,
                    referenced_table: TableRef::new(get::<String>(row, 1)?, get::<String>(row, 2)?),
                    referenced_column: get(row, 3)?,
                })
            })
            .collect::<Result<_>>()?;

        Ok(TableDetails {
            columns,
            primary_key,
            foreign_keys,
            indexes,
            estimated_rows,
        })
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
            outcomes.push(Outcome::Rows(result_set(columns, rows)));
        }
        // A later statement that failed left its error behind.
        result.drop_result().await.map_err(sql_error)?;
        Ok(outcomes)
    }

    async fn browse(&self, browse: &Browse) -> Result<ResultSet> {
        let rows = self
            .statement_rows(&Dialect::MariaDb.browse(browse))
            .await?;
        Ok(result_set(browse.columns.clone(), rows))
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

fn result_set(columns: Vec<Column>, rows: Vec<Row>) -> ResultSet {
    let kinds: Vec<_> = columns.iter().map(|column| column.kind).collect();
    let mut set = ResultSet::new(columns);
    for row in rows {
        set.push_row(
            kinds
                .iter()
                .zip(row.unwrap())
                .map(|(kind, value)| text::cell(*kind, value)),
        );
    }
    set
}

/// The parameters of a built statement, each one text that the server
/// converts to the type the statement needs.
fn params(statement: &Statement) -> Params {
    if statement.params.is_empty() {
        return Params::Empty;
    }
    Params::Positional(
        statement
            .params
            .iter()
            .map(|param| Value::from(param.as_str()))
            .collect(),
    )
}

fn mariadb_column_info(row: &Row, offset: usize) -> Result<ColumnInfo> {
    let data_type: String = get(row, offset + 2)?;
    // A nullable column without a default reports the default
    // `NULL`; a string default comes quoted, as `'new'`. The
    // server fills an `AUTO_INCREMENT` column, as a sequence
    // default does on Postgres.
    let default: Option<String> = get(row, offset + 4)?;
    let default = if get::<Option<bool>>(row, offset + 6)?.unwrap_or(false) {
        Some("auto_increment".to_owned())
    } else {
        default.filter(|default| default != "NULL")
    };
    let comment: Option<String> = get(row, offset + 5)?;
    Ok(ColumnInfo {
        column: Column {
            name: get(row, offset)?,
            db_type: get(row, offset + 1)?,
            kind: text::catalog_kind(&data_type),
        },
        nullable: get(row, offset + 3)?,
        default,
        comment: comment.filter(|comment| !comment.is_empty()),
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
