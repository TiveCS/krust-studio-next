//! SQL stores. Each driver implements [`SqlDriver`]. [`Dialect`] holds the
//! pure SQL builders: identifier quoting, filters, browse pages, change sets,
//! and structure changes ([`ddl`]).

pub mod browse;
pub mod ddl;
mod dialect;
pub mod edit;
pub mod mariadb;
pub mod postgres;
pub mod query;
pub mod reconnect;
mod tls;

use std::fmt;

use async_trait::async_trait;

pub use dialect::Dialect;

use crate::model::{Cell, Column, Filter, ResultSet, Sort};

pub type Result<T, E = SqlError> = std::result::Result<T, E>;

/// One open SQL session.
///
/// A driver holds one connection, so session state such as `SET` or a
/// transaction that [`SqlDriver::execute`] opens applies to every call. Calls
/// from several tasks run one at a time. Call the methods on the core tokio
/// runtime ([`crate::spawn`]).
#[async_trait]
pub trait SqlDriver: Send + Sync {
    fn dialect(&self) -> Dialect;

    /// Schemas the user can use, without the system schemas. On MariaDB a
    /// schema is a database.
    async fn schemas(&self) -> Result<Vec<String>>;

    /// Tables and views in `schema`, by name.
    async fn tables(&self, schema: &str) -> Result<Vec<TableInfo>>;

    /// Columns, primary key, foreign keys, indexes, and the row estimate of one
    /// table. A table that does not exist comes back with no columns.
    async fn describe(&self, table: &TableRef) -> Result<TableDetails>;

    /// The foreign keys of other tables that point at `table`, by table and
    /// constraint name. A key of `table` that points at `table` itself is in
    /// its [`TableDetails::foreign_keys`], not here. The search covers every
    /// schema, so on MariaDB it reads the keys of every table on the server.
    async fn referenced_by(&self, table: &TableRef) -> Result<Vec<ReferencingKey>>;

    /// Runs SQL that the user wrote, which may hold several statements, and
    /// returns one outcome per statement. Cells hold the server's text form.
    async fn execute(&self, sql: &str) -> Result<Vec<Outcome>>;

    /// Reads one page of a table. Cells hold the server's text form, and the
    /// result has the columns of `browse.columns`.
    async fn browse(&self, browse: &Browse) -> Result<ResultSet>;

    /// Counts the rows of `table` that match `filter`. The server reads every
    /// matching row, so on a big table this takes a while.
    async fn count(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64>;

    /// The planner's guess at the number of rows of `table` that match
    /// `filter`, without reading them.
    async fn estimate(&self, table: &TableRef, filter: Option<&Filter>) -> Result<u64>;

    /// Runs `statements` in one transaction and returns the rows each one
    /// changed. Each statement must change a row: an update or a delete
    /// whose key matches no row fails with [`SqlError::NoRow`]. A failure
    /// rolls back every statement.
    async fn apply(&self, statements: &[Statement]) -> Result<Vec<u64>>;

    /// Runs structure changes: the statements of [`Dialect::schema_change`],
    /// in order. Each goes on its own through the extended protocol, which
    /// takes one statement, so no text inside one can start another. On
    /// Postgres they run in one transaction, and a failure undoes all of
    /// them. MariaDB commits each DDL statement as it runs, so the ones
    /// before a failure stay: there, pass one change at a time
    /// ([`Dialect::transactional_ddl`]). A statement that waits longer than
    /// [`DDL_LOCK_TIMEOUT`] for a lock another session holds fails with
    /// [`SqlError::LockTimeout`]: a change waiting for an exclusive lock
    /// holds up every later read of the table.
    async fn apply_ddl(&self, statements: &[String]) -> Result<()>;

    /// The type to cast a column's values to when its type changes from
    /// `from` to `to`, or `None` when the server converts them itself. A
    /// Postgres type change converts with an assignment cast where one
    /// exists, which fails on a value that does not fit, and refuses the
    /// change otherwise ("cannot be cast automatically"); then an explicit
    /// cast is needed ([`ddl::SchemaChange::AlterColumn`]). The answer names
    /// the new type without its modifier, so that the server's assignment to
    /// `to` still checks the length and a value too long fails instead of
    /// being cut. MariaDB converts every type change itself.
    async fn type_cast(&self, _from: &str, _to: &str) -> Result<Option<String>> {
        Ok(None)
    }

    /// Counts the rows of `table` that the foreign key `key` would refuse:
    /// rows whose values match no row of the table it points at
    /// ([`Dialect::count_unmatched`]). The server reads every row of
    /// `table`, so on a big table this takes a while.
    async fn count_unmatched(&self, table: &TableRef, key: &ForeignKey) -> Result<u64> {
        let sql = self.dialect().count_unmatched(table, key);
        let outcomes = self.execute(&sql).await?;
        let count = match outcomes.first() {
            Some(Outcome::Rows(rows)) => rows.rows().next().and_then(|row| match row.first() {
                Some(Cell::Text(text)) => text.parse().ok(),
                _ => None,
            }),
            _ => None,
        };
        count.ok_or_else(|| no_rows_counted(&sql))
    }

    /// Databases selectable on this server. On MariaDB a database is a schema.
    async fn databases(&self) -> Result<Vec<String>> {
        self.schemas().await
    }

    /// Currently active database for unqualified queries on this session, if known.
    async fn current_database(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Switches the session's active schema (`USE` on MariaDB, `SET search_path` on Postgres).
    async fn use_schema(&self, _schema: &str) -> Result<()> {
        Ok(())
    }

    /// The enums and domains that the database defines, which a column's
    /// type can name. MariaDB has none.
    async fn named_types(&self) -> Result<Vec<NamedType>> {
        Ok(Vec::new())
    }

    /// Loads tables, views, their columns and their keys across `schemas` in
    /// `schemas` slice order.
    async fn catalog_tables(&self, schemas: &[String]) -> Result<Vec<query::CatalogTable>> {
        let mut tables = Vec::new();
        for schema in schemas {
            for info in self.tables(schema).await? {
                let details = self.describe(&TableRef::new(schema, &info.name)).await?;
                let keys = details.indexes.into_iter().filter(|index| index.unique);
                tables.push(query::CatalogTable {
                    schema: schema.clone(),
                    name: info.name,
                    kind: info.kind,
                    columns: details.columns,
                    keys: keys
                        .map(|index| query::CatalogKey {
                            columns: index.columns,
                            primary: index.primary,
                        })
                        .collect(),
                });
            }
        }
        Ok(tables)
    }

    /// Asks the server to stop the call that runs now on this session. The
    /// stopped call returns [`SqlError::Canceled`].
    async fn cancel(&self) -> Result<()>;

    /// Checks that the session's connection still answers. Fails with
    /// [`SqlError::Connection`] when the server closed it, the network
    /// dropped it, or it gives no answer within [`PING_TIMEOUT`]. The timeout
    /// starts once the session is free, so a long call that runs now does not
    /// count against it.
    async fn ping(&self) -> Result<()> {
        Ok(())
    }
}

/// How long [`SqlDriver::ping`] waits for an answer.
pub const PING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a structure change waits for a lock on a table that another
/// session uses ([`SqlDriver::apply_ddl`]).
pub const DDL_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn no_rows_counted(sql: &str) -> SqlError {
    SqlError::Connection(format!("the count returned no number: {sql}"))
}

fn ping_timed_out() -> SqlError {
    SqlError::Connection(format!(
        "the server did not answer within {} seconds",
        PING_TIMEOUT.as_secs()
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TableRef {
    pub schema: String,
    pub name: String,
}

impl TableRef {
    pub fn new(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableInfo {
    pub name: String,
    pub kind: TableKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableKind {
    Table,
    View,
    MaterializedView,
    ForeignTable,
}

/// A type that a database defines: a Postgres enum or domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedType {
    pub schema: String,
    /// The type as SQL names it, with its schema when the session needs it.
    pub sql: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableDetails {
    pub kind: TableKind,
    pub columns: Vec<ColumnInfo>,
    /// Primary key columns in key order. Empty when the table has no primary
    /// key, and then the table is read-only.
    pub primary_key: Vec<String>,
    /// The table's foreign keys, by constraint name.
    pub foreign_keys: Vec<ForeignKey>,
    pub indexes: Vec<IndexInfo>,
    /// The row count from the catalog statistics. `None` when the table was
    /// never analyzed.
    pub estimated_rows: Option<u64>,
}

/// A foreign key constraint: columns of a table that point at a key of
/// another (or the same) table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKey {
    /// The constraint's name, which a drop names.
    pub name: String,
    /// Each column of the key with the column it points at, in key order.
    pub columns: Vec<ForeignKeyColumn>,
    pub referenced_table: TableRef,
    /// What happens to the pointing rows when the row they point at goes.
    pub on_delete: ReferentialAction,
    /// What happens to the pointing rows when the key they point at changes.
    pub on_update: ReferentialAction,
    pub options: KeyOptions,
}

/// What else a Postgres foreign key can have. krust offers none of it, and a
/// change of the key keeps it. Always the default on MariaDB.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyOptions {
    /// `MATCH FULL`: the columns are all `NULL`, or none is.
    pub match_full: bool,
    pub deferrable: Deferrable,
    /// Our columns that `ON DELETE SET NULL` or `SET DEFAULT` sets. Empty
    /// when it sets every column of the key.
    pub delete_columns: Vec<String>,
    pub comment: Option<String>,
}

/// Whether a transaction can put off the check of a foreign key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Deferrable {
    #[default]
    No,
    /// `DEFERRABLE`, checked at once unless the transaction says otherwise.
    Immediate,
    /// `DEFERRABLE INITIALLY DEFERRED`: checked at the commit.
    Deferred,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKeyColumn {
    pub column: String,
    pub referenced_column: String,
}

/// A foreign key of another table that points at the table asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferencingKey {
    /// The table that holds the foreign key.
    pub table: TableRef,
    pub key: ForeignKey,
}

/// A foreign key's rule for a delete or a key change of the row it points at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReferentialAction {
    /// The change fails while rows point at the row. Postgres checks at the
    /// end of the statement; MariaDB treats it as `Restrict`.
    #[default]
    NoAction,
    /// The change fails at once while rows point at the row.
    Restrict,
    /// The pointing rows follow: they are deleted, or take the new key.
    Cascade,
    /// The pointing columns become `NULL`.
    SetNull,
    /// The pointing columns take their default.
    SetDefault,
}

impl ReferentialAction {
    /// The rule as SQL writes it after `ON DELETE` or `ON UPDATE`.
    pub fn sql(self) -> &'static str {
        match self {
            Self::NoAction => "NO ACTION",
            Self::Restrict => "RESTRICT",
            Self::Cascade => "CASCADE",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub column: Column,
    pub nullable: bool,
    /// What the server puts in the column when an insert leaves it out.
    pub default: Option<ColumnDefault>,
    pub comment: Option<String>,
    /// MariaDB: the column's collation when it is not the table's default.
    /// A column edit there restates the whole definition, which would
    /// otherwise reset it. Always `None` on Postgres.
    pub collation: Option<String>,
    /// MariaDB: the expression of `ON UPDATE`, such as
    /// `current_timestamp()`. Kept through a column edit like `collation`.
    /// Always `None` on Postgres.
    pub on_update: Option<String>,
    /// MariaDB: what else the column has, as the server names it, such as
    /// `INVISIBLE`. Kept through a column edit like `collation`. Always empty
    /// on Postgres.
    pub attributes: Vec<String>,
    /// MariaDB: the condition of the `CHECK` that is part of the column, such
    /// as the ``json_valid(`doc`)`` of a `json` column. Kept through a column
    /// edit like `collation`. A constraint of the table is not listed. Always
    /// `None` on Postgres, where an edit leaves every constraint in place.
    pub check: Option<String>,
    /// The server computes every value and refuses a written one: a
    /// generated column, or `GENERATED ALWAYS AS IDENTITY` on Postgres.
    pub generated: bool,
}

/// A column default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnDefault {
    /// A value, which the DDL writes as a string literal that the dialect
    /// escapes. The server casts it to the column type, so `0` suits a
    /// number column.
    Value(String),
    /// SQL that the server evaluates for each new row, such as `now()`. The
    /// catalog returns every default in this form, such as `'new'::text`.
    Expression(String),
    /// The server numbers new rows: an identity column on Postgres,
    /// `AUTO_INCREMENT` on MariaDB.
    AutoIncrement,
    /// The server computes the column from the others: `GENERATED ALWAYS AS
    /// (expression)`, `STORED` or `VIRTUAL`.
    Generated { expression: String, stored: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    /// Key columns in index order. An expression index lists the expression.
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// The index belongs to a `PRIMARY KEY` or `UNIQUE` constraint. Postgres
    /// drops such an index with its constraint, not with `DROP INDEX`.
    pub constraint: bool,
}

/// One page of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browse {
    pub table: TableRef,
    /// Columns to read, usually every column from [`SqlDriver::describe`].
    pub columns: Vec<Column>,
    pub filter: Option<Filter>,
    /// Add the primary key last so that pages do not overlap.
    pub sort: Vec<Sort>,
    /// The table's primary key columns, or none. A MariaDB read past the
    /// first page finds its rows by key first.
    pub primary_key: Vec<String>,
    pub limit: u32,
    /// Rows to skip. Ignored when `seek` is set.
    pub offset: u64,
    /// Read from a known row instead of counting `offset` rows past the
    /// start, so the server need not walk the rows before the page.
    pub seek: Option<Seek>,
    /// How many leading bytes of a binary value to keep: usually
    /// [`BYTES_PREVIEW_LEN`](crate::model::BYTES_PREVIEW_LEN).
    pub keep_bytes: usize,
}

/// A keyset read: the `limit` rows right after an anchor row in `sort`
/// order, or right before it when `backward`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seek {
    /// The anchor row's text for each column of `sort`, in order; `None`
    /// for `NULL`. It may stop before the last columns of `sort`: every row
    /// with these values is then an anchor row.
    pub values: Vec<Option<String>>,
    /// For each column of `sort`, whether it cannot hold `NULL`, such as a
    /// primary key column.
    pub not_null: Vec<bool>,
    pub backward: bool,
    /// Read the anchor row too, first.
    pub inclusive: bool,
}

/// SQL with its bound parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub sql: String,
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Param {
    /// Text that the database casts to the type the statement expects.
    Text(String),
    /// A binary value, sent as it is.
    Bytes(Vec<u8>),
}

impl From<&str> for Param {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

/// What one statement of a script returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Rows(ResultSet),
    /// A statement without a result set, with the rows it changed.
    Affected(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlError {
    /// The server rejected the statement or the login.
    Server(ServerError),
    /// [`SqlDriver::cancel`] or a statement timeout stopped the statement.
    Canceled,
    /// Connecting failed, or the connection broke: I/O, TLS, or protocol.
    Connection(String),
    /// The statement at this index of [`SqlDriver::apply`] changed no row:
    /// the row its key names is gone, or its key changed.
    NoRow { statement: usize },
    /// A structure change waited [`DDL_LOCK_TIMEOUT`] for a lock another
    /// session holds, and stopped.
    LockTimeout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerError {
    /// The SQLSTATE code on Postgres, such as `42P01`. The error number on
    /// MariaDB, such as `1062`.
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    /// The 1-based character offset in the SQL where the error was found.
    pub position: Option<u32>,
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(error) => write!(f, "{} ({})", error.message, error.code),
            Self::Canceled => f.write_str("the statement was canceled"),
            Self::Connection(message) => f.write_str(message),
            Self::NoRow { statement } => {
                write!(f, "statement {} matched no row", statement + 1)
            }
            Self::LockTimeout => write!(
                f,
                "the table is busy: another session holds a lock on it, so the change stopped \
                 after waiting {} seconds",
                DDL_LOCK_TIMEOUT.as_secs()
            ),
        }
    }
}

impl std::error::Error for SqlError {}
