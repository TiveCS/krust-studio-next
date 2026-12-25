use std::{fmt, net::SocketAddr, path::PathBuf, sync::Arc};

use crate::{
    model::{Cell, ConnectionConfig, Secret, SqlConfig, SshTunnel, StoreKind},
    redis::{RedisDriver, RedisError},
    s3::{S3Client, S3Error, host_and_port},
    sql::{
        Outcome, SqlDriver, SqlError, mariadb::MariaDbDriver, postgres::PgDriver,
        reconnect::ReconnectingDriver,
    },
    ssh::{KNOWN_HOSTS_ENV, KnownHosts, SshError, Tunnel},
};

#[derive(Clone)]
pub enum Session {
    Sql(Arc<dyn SqlDriver>),
    Redis(Arc<RedisDriver>),
    S3(Arc<S3Client>),
}

/// A dedicated SQL session for a SQL editor tab, isolated from the shared
/// browser session while keeping any backing SSH tunnel alive.
#[derive(Clone)]
pub struct QuerySession {
    driver: Arc<ReconnectingDriver>,
    _tunnel: Option<Arc<Tunnel>>,
}

impl QuerySession {
    pub fn driver(&self) -> Arc<dyn SqlDriver> {
        self.driver.clone()
    }

    /// How many times the session's connection dropped and was opened
    /// again. Each time, `SET` values, temporary tables and an open
    /// transaction were lost.
    pub fn reconnects(&self) -> u64 {
        self.driver.reconnects()
    }

    /// Opens the session's connection again now.
    pub async fn reconnect(&self) -> Result<(), SqlError> {
        self.driver.reconnect().await
    }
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

    /// Opens an isolated SQL driver for a SQL editor tab, reusing this
    /// connection's SSH tunnel without a second SSH handshake.
    pub async fn open_sql_driver(
        &self,
        config: &ConnectionConfig,
        password: Option<&Secret>,
    ) -> Result<QuerySession, ConnectError> {
        let tunnel_addr = self.tunnel_addr();
        let (kind, sql) = match config {
            ConnectionConfig::Postgres(sql) => (SqlKind::Postgres, sql),
            ConnectionConfig::MariaDb(sql) => (SqlKind::MariaDb, sql),
            other => return Err(ConnectError::NotSql(other.kind())),
        };
        let first = open_sql(kind, sql, password, tunnel_addr)
            .await
            .map_err(ConnectError::Sql)?;
        Ok(QuerySession {
            driver: reconnecting(kind, sql, password, tunnel_addr, first),
            _tunnel: self.tunnel.clone(),
        })
    }

    /// Opens an isolated SQL driver against `database` (when `Some`), reusing
    /// this connection's SSH tunnel.
    pub async fn open_sql_driver_in_database(
        &self,
        config: &ConnectionConfig,
        password: Option<&Secret>,
        database: Option<&str>,
    ) -> Result<QuerySession, ConnectError> {
        let mut adjusted = config.clone();
        if let Some(database) = database
            && let ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) = &mut adjusted
        {
            sql.database = Some(database.to_owned());
        }
        self.open_sql_driver(&adjusted, password).await
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// This store type has no SQL session.
    NotSql(StoreKind),
    Ssh(SshError),
    Sql(SqlError),
    Redis(RedisError),
    S3(S3Error),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSql(kind) => write!(f, "{} has no SQL editor", kind.label()),
            Self::Ssh(error) => error.fmt(f),
            Self::Sql(error) => error.fmt(f),
            Self::Redis(error) => error.fmt(f),
            Self::S3(error) => error.fmt(f),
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
            let driver = open_sql(SqlKind::Postgres, sql, password, tunnel_addr)
                .await
                .map_err(ConnectError::Sql)?;
            let version = server_version(&*driver, "SHOW server_version")
                .await
                .map_err(ConnectError::Sql)?;
            // Such as `17.12 (Debian 17.12-1.pgdg120+1)`.
            let version = version.split_whitespace().next().unwrap_or_default();
            let driver = reconnecting(SqlKind::Postgres, sql, password, tunnel_addr, driver);
            Ok(Connected {
                session: Session::Sql(driver),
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
            let driver = open_sql(SqlKind::MariaDb, sql, password, tunnel_addr)
                .await
                .map_err(ConnectError::Sql)?;
            let version = server_version(&*driver, "SELECT VERSION()")
                .await
                .map_err(ConnectError::Sql)?;
            let driver = reconnecting(SqlKind::MariaDb, sql, password, tunnel_addr, driver);
            Ok(Connected {
                session: Session::Sql(driver),
                server: mariadb_server(&version),
                tunnel: tunnel.map(Arc::new),
            })
        }
        ConnectionConfig::Redis(redis) => {
            let tunnel = open_tunnel(
                redis.ssh.as_ref(),
                ssh_secret,
                &redis.host,
                redis.port,
                known_hosts,
            )
            .await?;
            let tunnel_addr = tunnel.as_ref().map(Tunnel::local_addr);
            let driver = RedisDriver::connect_via(redis, password, tunnel_addr)
                .await
                .map_err(ConnectError::Redis)?;
            let server = driver.server_version().await.map_err(ConnectError::Redis)?;
            Ok(Connected {
                session: Session::Redis(Arc::new(driver)),
                server,
                tunnel: tunnel.map(Arc::new),
            })
        }
        ConnectionConfig::S3(s3) => {
            let (host, port) = host_and_port(s3).map_err(ConnectError::S3)?;
            let tunnel = open_tunnel(s3.ssh.as_ref(), ssh_secret, &host, port, known_hosts).await?;
            let tunnel_addr = tunnel.as_ref().map(Tunnel::local_addr);
            let client = S3Client::connect(s3, password, tunnel_addr)
                .await
                .map_err(ConnectError::S3)?;
            Ok(Connected {
                session: Session::S3(Arc::new(client)),
                server: "S3".into(),
                tunnel: tunnel.map(Arc::new),
            })
        }
    }
}

#[derive(Clone, Copy)]
enum SqlKind {
    Postgres,
    MariaDb,
}

async fn open_sql(
    kind: SqlKind,
    sql: &SqlConfig,
    password: Option<&Secret>,
    tunnel_addr: Option<SocketAddr>,
) -> Result<Arc<dyn SqlDriver>, SqlError> {
    Ok(match kind {
        SqlKind::Postgres => Arc::new(PgDriver::connect_via(sql, password, tunnel_addr).await?),
        SqlKind::MariaDb => Arc::new(MariaDbDriver::connect_via(sql, password, tunnel_addr).await?),
    })
}

/// Wraps `first` so that a dropped connection is opened again with the same
/// settings, password and SSH tunnel. The password stays in memory, never on
/// disk, for as long as the session lives.
fn reconnecting(
    kind: SqlKind,
    sql: &SqlConfig,
    password: Option<&Secret>,
    tunnel_addr: Option<SocketAddr>,
    first: Arc<dyn SqlDriver>,
) -> Arc<ReconnectingDriver> {
    let sql = Arc::new(sql.clone());
    let password = password.cloned();
    Arc::new(ReconnectingDriver::new(
        first,
        Box::new(move || {
            let sql = sql.clone();
            let password = password.clone();
            Box::pin(async move { open_sql(kind, &sql, password.as_ref(), tunnel_addr).await })
        }),
    ))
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
    use std::sync::Arc;

    use async_trait::async_trait;

    use super::{ConnectError, Connected, Session, mariadb_server};
    use crate::{
        model::{ConnectionConfig, Filter, RedisConfig, ResultSet, S3Config, StoreKind},
        sql::{
            Browse, Dialect, Outcome, ReferencingKey, SqlDriver, SqlError, Statement, TableDetails,
            TableInfo, TableRef,
        },
    };

    struct DummyDriver;

    #[async_trait]
    impl SqlDriver for DummyDriver {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        async fn schemas(&self) -> Result<Vec<String>, SqlError> {
            unimplemented!()
        }
        async fn tables(&self, _: &str) -> Result<Vec<TableInfo>, SqlError> {
            unimplemented!()
        }
        async fn describe(&self, _: &TableRef) -> Result<TableDetails, SqlError> {
            unimplemented!()
        }
        async fn referenced_by(&self, _: &TableRef) -> Result<Vec<ReferencingKey>, SqlError> {
            unimplemented!()
        }
        async fn execute(&self, _: &str) -> Result<Vec<Outcome>, SqlError> {
            unimplemented!()
        }
        async fn browse(&self, _: &Browse) -> Result<ResultSet, SqlError> {
            unimplemented!()
        }
        async fn count(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64, SqlError> {
            unimplemented!()
        }
        async fn estimate(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64, SqlError> {
            unimplemented!()
        }
        async fn apply(&self, _: &[Statement]) -> Result<Vec<u64>, SqlError> {
            unimplemented!()
        }
        async fn apply_ddl(&self, _: &[String]) -> Result<(), SqlError> {
            unimplemented!()
        }
        async fn cancel(&self) -> Result<(), SqlError> {
            unimplemented!()
        }
    }

    #[test]
    fn the_server_label_names_mariadb_or_mysql() {
        assert_eq!(mariadb_server("11.8.10-MariaDB-ubu2404"), "MariaDB 11.8.10");
        assert_eq!(mariadb_server("10.5.27-MariaDB-log"), "MariaDB 10.5.27");
        assert_eq!(mariadb_server("8.0.36"), "MySQL 8.0.36");
        assert_eq!(mariadb_server("8.4.3-commercial"), "MySQL 8.4.3");
    }

    #[tokio::test]
    async fn open_sql_driver_rejects_non_sql_configs() {
        let connected = Connected {
            session: Session::Sql(Arc::new(DummyDriver)),
            server: "PostgreSQL 17.12".into(),
            tunnel: None,
        };
        let redis = ConnectionConfig::Redis(RedisConfig {
            host: "127.0.0.1".into(),
            port: 6379,
            username: None,
            database: 0,
            tls: false,
            ssh: None,
        });
        assert_eq!(
            connected.open_sql_driver(&redis, None).await.err(),
            Some(ConnectError::NotSql(StoreKind::Redis))
        );

        let s3 = ConnectionConfig::S3(S3Config {
            endpoint: "http://127.0.0.1:19000".into(),
            region: "us-east-1".into(),
            access_key_id: "krust".into(),
            bucket: None,
            path_style: true,
            ssh: None,
        });
        assert_eq!(
            connected.open_sql_driver(&s3, None).await.err(),
            Some(ConnectError::NotSql(StoreKind::S3))
        );
    }
}
