use std::{fmt, net::SocketAddr, path::PathBuf, sync::Arc};

use crate::{
    model::{Cell, ConnectionConfig, Secret, SshTunnel, StoreKind},
    sql::{Outcome, SqlDriver, SqlError, mariadb::MariaDbDriver, postgres::PgDriver},
    ssh::{KNOWN_HOSTS_ENV, KnownHosts, SshError, Tunnel},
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
    tunnel: Option<Arc<Tunnel>>,
}

impl Connected {
    /// The local loopback address of the SSH tunnel backing this session, if
    /// any.
    pub fn tunnel_addr(&self) -> Option<SocketAddr> {
        self.tunnel.as_deref().map(Tunnel::local_addr)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// krust cannot open this store type yet.
    ComingSoon(StoreKind),
    Ssh(SshError),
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
            Self::Ssh(error) => error.fmt(f),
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
    ssh_secret: Option<&Secret>,
    known_hosts: Option<&KnownHosts>,
) -> Result<Connected, ConnectError> {
    match config {
        ConnectionConfig::Postgres(sql) => {
            let tunnel = open_tunnel(
                sql.ssh.as_ref(),
                ssh_secret,
                &sql.host,
                sql.port,
                known_hosts,
            )
            .await?;
            let tunnel_addr = tunnel.as_ref().map(Tunnel::local_addr);
            let driver = PgDriver::connect_via(sql, password, tunnel_addr)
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
                tunnel: tunnel.map(Arc::new),
            })
        }
        ConnectionConfig::MariaDb(sql) => {
            let tunnel = open_tunnel(
                sql.ssh.as_ref(),
                ssh_secret,
                &sql.host,
                sql.port,
                known_hosts,
            )
            .await?;
            let tunnel_addr = tunnel.as_ref().map(Tunnel::local_addr);
            let driver = MariaDbDriver::connect_via(sql, password, tunnel_addr)
                .await
                .map_err(ConnectError::Sql)?;
            let version = server_version(&driver, "SELECT VERSION()")
                .await
                .map_err(ConnectError::Sql)?;
            Ok(Connected {
                session: Session::Sql(Arc::new(driver)),
                server: mariadb_server(&version),
                tunnel: tunnel.map(Arc::new),
            })
        }
        other => Err(ConnectError::ComingSoon(other.kind())),
    }
}

async fn open_tunnel(
    ssh: Option<&SshTunnel>,
    ssh_secret: Option<&Secret>,
    target_host: &str,
    target_port: u16,
    known_hosts: Option<&KnownHosts>,
) -> Result<Option<Tunnel>, ConnectError> {
    let Some(ssh) = ssh else {
        return Ok(None);
    };
    let default_kh;
    let kh = match known_hosts {
        Some(kh) => kh,
        None => {
            default_kh = KnownHosts::default_path().ok_or_else(|| {
                ConnectError::Ssh(SshError::KnownHostsIo {
                    path: PathBuf::from("~/.ssh/known_hosts"),
                    reason: format!(
                        "no home folder: set {KNOWN_HOSTS_ENV} to the path of a known_hosts file"
                    ),
                })
            })?;
            &default_kh
        }
    };
    let tunnel = Tunnel::open(ssh, ssh_secret, target_host, target_port, kh)
        .await
        .map_err(ConnectError::Ssh)?;
    Ok(Some(tunnel))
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
