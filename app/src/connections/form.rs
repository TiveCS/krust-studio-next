//! The connection dialog's fields, and the parse from what the user typed to
//! a [`ConnectionConfig`]. Pure: no GPUI types, so the rules test without a
//! window.

use std::{collections::BTreeSet, path::PathBuf};

use krust_core::model::{ConnectionConfig, RedisConfig, S3Config, SqlConfig, StoreKind, TlsMode};

use super::ssh_form::{SshDraft, SshField};

/// The input a problem belongs to, so the dialog can show the message under
/// it and move the focus there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Name,
    Field(Field),
    Ssh(SshField),
    /// The "Databases to show" card.
    ShownSchemas,
}

/// What the user typed that can't be saved, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    pub slot: Slot,
    pub message: String,
}

impl Invalid {
    pub fn new(slot: Slot, message: impl Into<String>) -> Self {
        Self {
            slot,
            message: message.into(),
        }
    }
}

/// One text field of the dialog. Which fields show, and in which rows,
/// depends on the store kind ([`rows`]). The CA file shows in the TLS card
/// when the mode is Verify.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Host,
    Port,
    Database,
    User,
    Password,
    RedisDatabase,
    Endpoint,
    Region,
    AccessKey,
    Bucket,
    CaFile,
}

impl Field {
    pub const ALL: [Self; 11] = [
        Self::Host,
        Self::Port,
        Self::Database,
        Self::User,
        Self::Password,
        Self::RedisDatabase,
        Self::Endpoint,
        Self::Region,
        Self::AccessKey,
        Self::Bucket,
        Self::CaFile,
    ];

    /// The element id, for tests and accessibility.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Host => "field-host",
            Self::Port => "field-port",
            Self::Database => "field-database",
            Self::User => "field-user",
            Self::Password => "field-password",
            Self::RedisDatabase => "field-redis-database",
            Self::Endpoint => "field-endpoint",
            Self::Region => "field-region",
            Self::AccessKey => "field-access-key",
            Self::Bucket => "field-bucket",
            Self::CaFile => "field-ca-file",
        }
    }

    pub const fn label(self, kind: StoreKind) -> &'static str {
        match (self, kind) {
            (Self::Host, _) => "Host",
            (Self::Port, _) => "Port",
            (Self::Database, _) => "Database",
            (Self::User, StoreKind::Redis) => "Username",
            (Self::User, _) => "User",
            (Self::Password, StoreKind::S3) => "Secret access key",
            (Self::Password, _) => "Password",
            (Self::RedisDatabase, _) => "Database number",
            (Self::Endpoint, _) => "Endpoint",
            (Self::Region, _) => "Region",
            (Self::AccessKey, _) => "Access key ID",
            (Self::Bucket, _) => "Bucket",
            (Self::CaFile, _) => "CA certificate",
        }
    }

    pub const fn placeholder(self, kind: StoreKind) -> &'static str {
        match (self, kind) {
            (Self::Host, _) => "localhost or db.example.com",
            (Self::Port, _) => "",
            (Self::Database, StoreKind::Postgres) => "The user's database",
            (Self::Database, _) => "Optional",
            (Self::User, StoreKind::Redis) => "default",
            (Self::User, _) => "",
            (Self::Password, _) => "",
            (Self::RedisDatabase, _) => "0",
            (Self::Endpoint, _) => "https://s3.amazonaws.com",
            (Self::Region, _) => "us-east-1",
            (Self::AccessKey, _) => "",
            (Self::Bucket, _) => "All buckets",
            (Self::CaFile, _) => "The system's trusted roots",
        }
    }

    /// Fields that share a row get a wide and a narrow column.
    pub const fn is_narrow(self) -> bool {
        matches!(self, Self::Port | Self::RedisDatabase)
    }
}

/// The rows of text fields for each store kind.
pub fn rows(kind: StoreKind) -> &'static [&'static [Field]] {
    use Field::*;
    match kind {
        StoreKind::Postgres | StoreKind::MariaDb => {
            &[&[Host, Port], &[Database, User], &[Password]]
        }
        StoreKind::Redis => &[&[Host, Port], &[User, RedisDatabase], &[Password]],
        StoreKind::S3 => &[&[Endpoint], &[Region, AccessKey], &[Password], &[Bucket]],
    }
}

/// What the user typed and picked, before parsing. Text fields hold the raw
/// input; [`Draft::config`] trims and checks it.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub host: String,
    pub port: String,
    pub database: String,
    pub user: String,
    pub redis_database: String,
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    pub bucket: String,
    pub tls: TlsMode,
    /// The CA file path, used when `tls` is Verify.
    pub ca_file: String,
    pub redis_tls: bool,
    pub path_style: bool,
    pub ssh: SshDraft,
}

impl Draft {
    pub fn set(&mut self, field: Field, value: String) {
        let slot = match field {
            Field::Host => &mut self.host,
            Field::Port => &mut self.port,
            Field::Database => &mut self.database,
            Field::User => &mut self.user,
            Field::RedisDatabase => &mut self.redis_database,
            Field::Endpoint => &mut self.endpoint,
            Field::Region => &mut self.region,
            Field::AccessKey => &mut self.access_key,
            Field::Bucket => &mut self.bucket,
            Field::CaFile => &mut self.ca_file,
            // The password goes to the keychain, never into the config.
            Field::Password => return,
        };
        *slot = value;
    }

    /// The config for `kind`, or the first problem and the field it is in.
    ///
    /// A SQL config lists every schema: "Databases to show" is not needed to
    /// connect, so the dialog adds it on save ([`shown_schemas`]).
    pub fn config(&self, kind: StoreKind) -> Result<ConnectionConfig, Invalid> {
        let ssh = self.ssh.tunnel()?;
        Ok(match kind {
            StoreKind::Postgres | StoreKind::MariaDb => {
                let sql = SqlConfig {
                    host: required(&self.host, Field::Host, "Host")?,
                    port: port(&self.port)?,
                    user: required(&self.user, Field::User, "User")?,
                    database: optional(&self.database),
                    tls: self.tls,
                    ca_file: match self.tls {
                        TlsMode::VerifyFull => optional(&self.ca_file).map(PathBuf::from),
                        TlsMode::Disable | TlsMode::Prefer | TlsMode::Require => None,
                    },
                    ssh,
                    shown_schemas: None,
                };
                if kind == StoreKind::Postgres {
                    ConnectionConfig::Postgres(sql)
                } else {
                    ConnectionConfig::MariaDb(sql)
                }
            }
            StoreKind::Redis => ConnectionConfig::Redis(RedisConfig {
                host: required(&self.host, Field::Host, "Host")?,
                port: port(&self.port)?,
                username: optional(&self.user),
                database: match self.redis_database.trim() {
                    "" => 0,
                    text => text.parse().map_err(|_| {
                        Invalid::new(
                            Slot::Field(Field::RedisDatabase),
                            "Database number must be a whole number",
                        )
                    })?,
                },
                tls: self.redis_tls,
                ssh,
            }),
            StoreKind::S3 => {
                let endpoint = required(&self.endpoint, Field::Endpoint, "Endpoint")?;
                if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
                    return Err(Invalid::new(
                        Slot::Field(Field::Endpoint),
                        "Endpoint must start with http:// or https://",
                    ));
                }
                ConnectionConfig::S3(S3Config {
                    endpoint,
                    region: optional(&self.region).unwrap_or_else(|| "us-east-1".into()),
                    access_key_id: required(&self.access_key, Field::AccessKey, "Access key ID")?,
                    bucket: optional(&self.bucket),
                    path_style: self.path_style,
                    ssh,
                })
            }
        })
    }

    /// Fills the fields from a saved config.
    pub fn from_config(config: &ConnectionConfig) -> Self {
        let mut draft = Self::default();
        match config {
            ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) => {
                draft.host.clone_from(&sql.host);
                draft.port = sql.port.to_string();
                draft.user.clone_from(&sql.user);
                draft.database = sql.database.clone().unwrap_or_default();
                draft.tls = sql.tls;
                draft.ca_file = sql
                    .ca_file
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
            }
            ConnectionConfig::Redis(redis) => {
                draft.host.clone_from(&redis.host);
                draft.port = redis.port.to_string();
                draft.user = redis.username.clone().unwrap_or_default();
                draft.redis_database = redis.database.to_string();
                draft.redis_tls = redis.tls;
            }
            ConnectionConfig::S3(s3) => {
                draft.endpoint.clone_from(&s3.endpoint);
                draft.region.clone_from(&s3.region);
                draft.access_key.clone_from(&s3.access_key_id);
                draft.bucket = s3.bucket.clone().unwrap_or_default();
                draft.path_style = s3.path_style;
            }
        }
        draft.ssh = SshDraft::from_tunnel(config.ssh());
        draft
    }

    pub fn get(&self, field: Field) -> &str {
        match field {
            Field::Host => &self.host,
            Field::Port => &self.port,
            Field::Database => &self.database,
            Field::User => &self.user,
            Field::RedisDatabase => &self.redis_database,
            Field::Endpoint => &self.endpoint,
            Field::Region => &self.region,
            Field::AccessKey => &self.access_key,
            Field::Bucket => &self.bucket,
            Field::CaFile => &self.ca_file,
            Field::Password => "",
        }
    }
}

/// The connection name, or why it can't be saved.
pub fn name(text: &str) -> Result<String, Invalid> {
    match text.trim() {
        "" => Err(Invalid::new(Slot::Name, "Connection name is required")),
        text => Ok(text.to_owned()),
    }
}

/// "Databases to show" as saved: `None` for All, or the ticked names. "Only
/// these" with nothing ticked can't be saved.
pub fn shown_schemas(
    kind: StoreKind,
    picked: Option<&BTreeSet<String>>,
) -> Result<Option<BTreeSet<String>>, Invalid> {
    match picked {
        Some(names) if names.is_empty() => Err(Invalid::new(
            Slot::ShownSchemas,
            match kind {
                StoreKind::MariaDb => "Pick at least one database, or choose All",
                _ => "Pick at least one schema, or choose All",
            },
        )),
        picked => Ok(picked.cloned()),
    }
}

fn required(text: &str, field: Field, label: &str) -> Result<String, Invalid> {
    match text.trim() {
        "" => Err(Invalid::new(
            Slot::Field(field),
            format!("{label} is required"),
        )),
        text => Ok(text.to_owned()),
    }
}

fn optional(text: &str) -> Option<String> {
    Some(text.trim())
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn port(text: &str) -> Result<u16, Invalid> {
    text.trim()
        .parse()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| {
            Invalid::new(
                Slot::Field(Field::Port),
                "Port must be a whole number from 1 to 65535",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn postgres_draft() -> Draft {
        Draft {
            host: " 127.0.0.1 ".into(),
            port: "15432".into(),
            user: "krust".into(),
            database: "".into(),
            ..Draft::default()
        }
    }

    #[test]
    fn a_postgres_draft_trims_and_leaves_an_empty_database_to_the_server() {
        let config = postgres_draft().config(StoreKind::Postgres).unwrap();
        assert_eq!(
            config,
            ConnectionConfig::Postgres(SqlConfig {
                host: "127.0.0.1".into(),
                port: 15432,
                user: "krust".into(),
                database: None,
                tls: TlsMode::Prefer,
                ca_file: None,
                ssh: None,
                shown_schemas: None,
            })
        );
        assert_eq!(
            Draft::from_config(&config).config(StoreKind::Postgres),
            Ok(config)
        );
    }

    #[test]
    fn only_verify_keeps_the_ca_file() {
        let mut draft = Draft {
            tls: TlsMode::VerifyFull,
            ca_file: " C:\\certs\\ca.pem ".into(),
            ..postgres_draft()
        };
        let config = draft.config(StoreKind::MariaDb).unwrap();
        let ConnectionConfig::MariaDb(sql) = &config else {
            panic!("a MariaDB config");
        };
        assert_eq!(sql.ca_file, Some(PathBuf::from("C:\\certs\\ca.pem")));
        assert_eq!(
            Draft::from_config(&config).config(StoreKind::MariaDb),
            Ok(config)
        );

        draft.tls = TlsMode::Require;
        let ConnectionConfig::Postgres(sql) = draft.config(StoreKind::Postgres).unwrap() else {
            panic!("a Postgres config");
        };
        assert_eq!(sql.ca_file, None);
        draft.tls = TlsMode::VerifyFull;
        draft.ca_file = "  ".into();
        let ConnectionConfig::Postgres(sql) = draft.config(StoreKind::Postgres).unwrap() else {
            panic!("a Postgres config");
        };
        assert_eq!(
            sql.ca_file, None,
            "an empty field trusts the system's roots"
        );
    }

    #[test]
    fn bad_input_names_the_field() {
        type Edit = fn(&mut Draft);
        const PORT: &str = "Port must be a whole number from 1 to 65535";
        let cases: [(Edit, Field, &str); 5] = [
            (|d| d.host = "  ".into(), Field::Host, "Host is required"),
            (|d| d.user = String::new(), Field::User, "User is required"),
            (|d| d.port = "abc".into(), Field::Port, PORT),
            (|d| d.port = "0".into(), Field::Port, PORT),
            (|d| d.port = "70000".into(), Field::Port, PORT),
        ];
        for (edit, field, message) in cases {
            let mut draft = postgres_draft();
            edit(&mut draft);
            assert_eq!(
                draft.config(StoreKind::Postgres),
                Err(Invalid::new(Slot::Field(field), message))
            );
        }
        assert_eq!(
            name(" "),
            Err(Invalid::new(Slot::Name, "Connection name is required"))
        );
    }

    #[test]
    fn only_these_with_nothing_ticked_is_refused_under_the_card() {
        let picked = BTreeSet::from(["shop".to_owned()]);
        assert_eq!(shown_schemas(StoreKind::MariaDb, None), Ok(None));
        assert_eq!(
            shown_schemas(StoreKind::MariaDb, Some(&picked)),
            Ok(Some(picked))
        );
        assert_eq!(
            shown_schemas(StoreKind::MariaDb, Some(&BTreeSet::new())),
            Err(Invalid::new(
                Slot::ShownSchemas,
                "Pick at least one database, or choose All"
            ))
        );
        assert_eq!(
            shown_schemas(StoreKind::Postgres, Some(&BTreeSet::new())),
            Err(Invalid::new(
                Slot::ShownSchemas,
                "Pick at least one schema, or choose All"
            ))
        );
    }

    #[test]
    fn s3_needs_an_http_endpoint_and_defaults_the_region() {
        let mut draft = Draft {
            endpoint: "127.0.0.1:19000".into(),
            access_key: "krust".into(),
            path_style: true,
            ..Draft::default()
        };
        assert_eq!(
            draft.config(StoreKind::S3),
            Err(Invalid::new(
                Slot::Field(Field::Endpoint),
                "Endpoint must start with http:// or https://"
            ))
        );
        draft.endpoint = "http://127.0.0.1:19000".into();
        let ConnectionConfig::S3(s3) = draft.config(StoreKind::S3).unwrap() else {
            panic!("an S3 config");
        };
        assert_eq!(s3.region, "us-east-1");
        assert!(s3.path_style);
    }

    #[test]
    fn every_kind_lays_out_each_field_once_and_the_password_never_reaches_the_draft() {
        for kind in StoreKind::ALL {
            let fields: Vec<Field> = rows(kind)
                .iter()
                .flat_map(|row| row.iter().copied())
                .collect();
            let unique: std::collections::HashSet<_> = fields.iter().collect();
            assert_eq!(fields.len(), unique.len(), "{kind:?}");
            assert!(fields.contains(&Field::Password), "{kind:?}");
        }
        let mut draft = Draft::default();
        draft.set(Field::Password, "secret".into());
        assert!(!format!("{draft:?}").contains("secret"));
    }

    #[test]
    fn ssh_tunnel_round_trips_through_draft() {
        use krust_core::model::{SshAuth, SshTunnel};

        use super::super::ssh_form::SshAuthKind;

        let draft = Draft {
            ssh: SshDraft {
                enabled: true,
                host: "bastion.example.com".into(),
                port: "12222".into(),
                user: "ops".into(),
                auth: SshAuthKind::KeyFile,
                key_path: "~/.ssh/id_ed25519".into(),
            },
            ..postgres_draft()
        };
        let config = draft.config(StoreKind::Postgres).unwrap();
        assert_eq!(
            config.ssh(),
            Some(&SshTunnel {
                host: "bastion.example.com".into(),
                port: 12222,
                user: "ops".into(),
                auth: SshAuth::KeyFile {
                    path: PathBuf::from("~/.ssh/id_ed25519"),
                },
            })
        );
        assert_eq!(
            Draft::from_config(&config).config(StoreKind::Postgres),
            Ok(config)
        );
    }
}
