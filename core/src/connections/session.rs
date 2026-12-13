use std::{fmt, sync::Arc};

use crate::{
    model::{Cell, ConnectionConfig, Secret, StoreKind},
    sql::{Outcome, SqlDriver, SqlError, mariadb::MariaDbDriver, postgres::PgDriver},
};

/// An open connection to one store. Redis and S3 add their own variants.
#[derive(Clone)]
pub enum Session {
    Sql(Arc<dyn SqlDriver>),
}

/// A session and the server it reached, such as `PostgreSQL 17.12` or
/// `MariaDB 11.8.10`.
#[derive(Clone)]
pub struct Connected {
    pub session: Session,
    pub server: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// krust cannot open this store type yet.
    ComingSoon(StoreKind),
    /// SSH tunnels come in a later version. krust refuses the connection
    /// rather than skip the tunnel and connect directly.
    SshComingSoon,
    Sql(SqlError),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ComingSoon(kind) => write!(
                f,
                "Coming soon: krust cannot open {} connections yet",
                kind.label()
            ),
            Self::SshComingSoon => f.write_str("Coming in a later version: SSH tunnels"),
            Self::Sql(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ConnectError {}

/// Opens a session to the store that `config` names.
///
/// Run this on the core tokio runtime ([`crate::spawn`]): the session's I/O
/// stays on the runtime that connects.
pub async fn connect(
    config: &ConnectionConfig,
    password: Option<&Secret>,
) -> Result<Connected, ConnectError> {
    if config.ssh().is_some() {
        return Err(ConnectError::SshComingSoon);
    }
    match config {
        ConnectionConfig::Postgres(sql) => {
            let driver = PgDriver::connect(sql, password)
                .await
                .map_err(ConnectError::Sql)?;
            let version = server_version(&driver, "SHOW server_version")
                .await
                .map_err(ConnectError::Sql)?;
            // Such as `17.12 (Debian 17.12-1.pgdg120+1)`.
            let version = version.split_whitespace().next().unwrap_or_default();
            Ok(Connected {
                session: Session::Sql(Arc::new(driver)),
                server: format!("PostgreSQL {version}"),
            })
        }
        ConnectionConfig::MariaDb(sql) => {
            let driver = MariaDbDriver::connect(sql, password)
                .await
                .map_err(ConnectError::Sql)?;
            let version = server_version(&driver, "SELECT VERSION()")
                .await
                .map_err(ConnectError::Sql)?;
            Ok(Connected {
                session: Session::Sql(Arc::new(driver)),
                server: mariadb_server(&version),
            })
        }
        other => Err(ConnectError::ComingSoon(other.kind())),
    }
}

/// The text of the one value that `sql` returns.
async fn server_version(driver: &dyn SqlDriver, sql: &str) -> Result<String, SqlError> {
    let outcomes = driver.execute(sql).await?;
    let version = match outcomes.first() {
        Some(Outcome::Rows(rows)) if !rows.is_empty() => match &rows.row(0)[0] {
            Cell::Text(text) => text.clone(),
            Cell::Null | Cell::Bytes { .. } => String::new(),
        },
        _ => String::new(),
    };
    Ok(version)
}

/// The product and version from `VERSION()`, without the build details:
/// `11.8.10-MariaDB-ubu2404` is `MariaDB 11.8.10`, and `8.0.36` is
/// `MySQL 8.0.36`.
fn mariadb_server(version: &str) -> String {
    let product = if version.contains("MariaDB") {
        "MariaDB"
    } else {
        "MySQL"
    };
    let number = version.split('-').next().unwrap_or_default();
    format!("{product} {number}")
}

#[cfg(test)]
mod tests {
    use super::mariadb_server;

    #[test]
    fn the_server_label_names_mariadb_or_mysql() {
        assert_eq!(mariadb_server("11.8.10-MariaDB-ubu2404"), "MariaDB 11.8.10");
        assert_eq!(mariadb_server("10.5.27-MariaDB-log"), "MariaDB 10.5.27");
        assert_eq!(mariadb_server("8.0.36"), "MySQL 8.0.36");
        assert_eq!(mariadb_server("8.4.3-commercial"), "MySQL 8.4.3");
    }
}
