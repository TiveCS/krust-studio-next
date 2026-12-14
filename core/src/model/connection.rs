use std::{collections::BTreeSet, fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

/// A saved connection: how the user sees it and how krust reaches the store.
///
/// The type holds no secrets, so serializing it can never write a password.
/// Secrets travel as [`Secret`] values that the caller loads from the OS
/// keychain: the password (SQL and Redis), the S3 secret access key, and the
/// SSH password or key passphrase.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: ConnectionId,
    pub name: String,
    pub color: ColorPreset,
    /// A lucide icon name, such as `database`.
    pub icon: String,
    /// Turns on the extra guards for production data (see "Production
    /// connections" in the UI spec).
    #[serde(default)]
    pub production: bool,
    pub config: ConnectionConfig,
}

/// Identifies a saved connection, and keys its keychain entries.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(String);

impl ConnectionId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The eight connection colors in the design.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorPreset {
    Blue,
    Teal,
    Green,
    Gray,
    Purple,
    Amber,
    Rust,
    Red,
}

impl ColorPreset {
    pub const ALL: [Self; 8] = [
        Self::Blue,
        Self::Teal,
        Self::Green,
        Self::Gray,
        Self::Purple,
        Self::Amber,
        Self::Rust,
        Self::Red,
    ];

    /// The color as `0xRRGGBB`.
    pub const fn rgb(self) -> u32 {
        match self {
            Self::Blue => 0x6C9EF8,
            Self::Teal => 0x3CC7B5,
            Self::Green => 0x9ECE6A,
            Self::Gray => 0xA9ADB6,
            Self::Purple => 0xB4A0F5,
            Self::Amber => 0xE5B54B,
            Self::Rust => 0xF07A3A,
            Self::Red => 0xF26D6D,
        }
    }
}

/// How to reach one store. Each store type has its own variant, so a Redis
/// connection cannot carry a SQL database name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ConnectionConfig {
    Postgres(SqlConfig),
    MariaDb(SqlConfig),
    Redis(RedisConfig),
    S3(S3Config),
}

impl ConnectionConfig {
    pub fn kind(&self) -> StoreKind {
        match self {
            Self::Postgres(_) => StoreKind::Postgres,
            Self::MariaDb(_) => StoreKind::MariaDb,
            Self::Redis(_) => StoreKind::Redis,
            Self::S3(_) => StoreKind::S3,
        }
    }

    pub fn ssh(&self) -> Option<&SshTunnel> {
        match self {
            Self::Postgres(config) | Self::MariaDb(config) => config.ssh.as_ref(),
            Self::Redis(config) => config.ssh.as_ref(),
            Self::S3(config) => config.ssh.as_ref(),
        }
    }
}

/// The store type of a connection, without its settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StoreKind {
    Postgres,
    MariaDb,
    Redis,
    S3,
}

impl StoreKind {
    pub const ALL: [Self; 4] = [Self::Postgres, Self::MariaDb, Self::Redis, Self::S3];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::MariaDb => "MariaDB",
            Self::Redis => "Redis",
            Self::S3 => "S3",
        }
    }

    /// The server's usual port. S3 takes an endpoint URL instead.
    pub const fn default_port(self) -> Option<u16> {
        match self {
            Self::Postgres => Some(5432),
            Self::MariaDb => Some(3306),
            Self::Redis => Some(6379),
            Self::S3 => None,
        }
    }

    /// The lucide icon a new connection of this kind starts with.
    pub const fn default_icon(self) -> &'static str {
        match self {
            Self::Postgres | Self::MariaDb => "database",
            Self::Redis => "layers",
            Self::S3 => "cloud",
        }
    }

    pub const fn default_color(self) -> ColorPreset {
        match self {
            Self::Postgres => ColorPreset::Blue,
            Self::MariaDb => ColorPreset::Teal,
            Self::Redis => ColorPreset::Red,
            Self::S3 => ColorPreset::Amber,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// The database to open. `None` lets the server choose: Postgres opens
    /// the database named after the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default)]
    pub tls: TlsMode,
    /// The PEM file of the certificate authorities that
    /// [`TlsMode::VerifyFull`] trusts, in place of the system's roots, as
    /// `libpq`'s `sslrootcert`. The other modes ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshTunnel>,
    /// The schemas the sidebar tree lists ("Databases to show"; a MariaDB
    /// schema is a database). `None` lists all of them. A file from before
    /// this field loads as `None`, and `None` is not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_schemas: Option<BTreeSet<String>>,
}

/// TLS for a SQL connection, with the meaning that `libpq` gives each mode.
///
/// Only `VerifyFull` checks the server certificate. The other modes protect
/// against eavesdropping but not against a server that impersonates the
/// real one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    /// Never use TLS.
    Disable,
    /// Use TLS when the server offers it, and plain TCP otherwise.
    #[default]
    Prefer,
    /// Use TLS, and fail when the server does not offer it.
    Require,
    /// Use TLS, and fail unless the server's certificate chains to a trusted
    /// root and names the host krust connects to.
    #[serde(rename = "verify-full")]
    VerifyFull,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedisConfig {
    pub host: String,
    pub port: u16,
    /// The ACL user. `None` uses the `default` user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default)]
    pub database: u32,
    #[serde(default)]
    pub tls: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshTunnel>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3Config {
    /// The endpoint URL, such as `http://127.0.0.1:19000`.
    pub endpoint: String,
    pub region: String,
    pub access_key_id: String,
    /// The bucket to open. `None` lists every bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Address buckets as `endpoint/bucket` instead of `bucket.endpoint`.
    #[serde(default)]
    pub path_style: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshTunnel>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnel {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
}

/// How the SSH tunnel logs in. The password or the key passphrase is a
/// [`Secret`], not part of the config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum SshAuth {
    Password,
    KeyFile { path: PathBuf },
    Agent,
}

/// A password or key that must never reach a file or a log.
///
/// `Secret` has no `Serialize` impl, and its `Debug` output hides the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The saved-connections file format. A change here breaks files that
    /// users already have.
    #[test]
    fn connection_serializes_as_tagged_json_without_secrets() {
        let connection = Connection {
            id: ConnectionId::new("c1"),
            name: "Shop".into(),
            color: ColorPreset::Blue,
            icon: "database".into(),
            production: true,
            config: ConnectionConfig::Postgres(SqlConfig {
                host: "db.example.com".into(),
                port: 5432,
                user: "krust".into(),
                database: Some("shop".into()),
                tls: TlsMode::VerifyFull,
                ca_file: Some("/etc/ssl/shop-ca.pem".into()),
                ssh: Some(SshTunnel {
                    host: "bastion.example.com".into(),
                    port: 22,
                    user: "ops".into(),
                    auth: SshAuth::KeyFile {
                        path: "/home/ops/.ssh/id_ed25519".into(),
                    },
                }),
                shown_schemas: None,
            }),
        };
        let json = serde_json::to_value(&connection).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "c1",
                "name": "Shop",
                "color": "blue",
                "icon": "database",
                "production": true,
                "config": {
                    "kind": "postgres",
                    "host": "db.example.com",
                    "port": 5432,
                    "user": "krust",
                    "database": "shop",
                    "tls": "verify-full",
                    "ca_file": "/etc/ssl/shop-ca.pem",
                    "ssh": {
                        "host": "bastion.example.com",
                        "port": 22,
                        "user": "ops",
                        "auth": { "method": "key_file", "path": "/home/ops/.ssh/id_ed25519" }
                    }
                }
            })
        );
        let back: Connection = serde_json::from_value(json).unwrap();
        assert_eq!(back, connection);
    }

    #[test]
    fn optional_fields_take_their_defaults() {
        let config: ConnectionConfig = serde_json::from_str(
            r#"{ "kind": "mariadb", "host": "127.0.0.1", "port": 13306, "user": "krust" }"#,
        )
        .unwrap();
        assert_eq!(
            config,
            ConnectionConfig::MariaDb(SqlConfig {
                host: "127.0.0.1".into(),
                port: 13306,
                user: "krust".into(),
                database: None,
                tls: TlsMode::Prefer,
                ca_file: None,
                ssh: None,
                shown_schemas: None,
            })
        );
    }

    #[test]
    fn secret_debug_hides_the_value() {
        let secret = Secret::new("hunter2");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        assert_eq!(secret.expose(), "hunter2");
    }
}
