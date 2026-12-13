use std::{fmt, sync::Arc};

use crate::{
    model::{Cell, ConnectionConfig, Secret, StoreKind},
    sql::{Outcome, SqlDriver, SqlError, postgres::PgDriver},
};

/// An open connection to one store. Redis and S3 add their own variants.
#[derive(Clone)]
pub enum Session {
    Sql(Arc<dyn SqlDriver>),
}

/// A session and the server it reached, such as `PostgreSQL 17.12`.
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
            let version = server_version(&driver).await.map_err(ConnectError::Sql)?;
            Ok(Connected {
                session: Session::Sql(Arc::new(driver)),
                server: format!("PostgreSQL {version}"),
            })
        }
        other => Err(ConnectError::ComingSoon(other.kind())),
    }
}

/// The server version without the build details, such as `17.12`.
async fn server_version(driver: &dyn SqlDriver) -> Result<String, SqlError> {
    let outcomes = driver.execute("SHOW server_version").await?;
    let version = match outcomes.first() {
        Some(Outcome::Rows(rows)) if !rows.is_empty() => match &rows.row(0)[0] {
            Cell::Text(text) => text
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned(),
            Cell::Null | Cell::Bytes { .. } => String::new(),
        },
        _ => String::new(),
    };
    Ok(version)
}
