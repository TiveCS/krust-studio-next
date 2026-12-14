use std::{
    collections::HashSet,
    env, fmt,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::secrets::{Keychain, SecretError, SecretStore};
use crate::model::{Connection, ConnectionId, Secret, SshAuth, SshTunnel};

/// The file in the config folder that holds every saved connection.
pub const FILE_NAME: &str = "connections.json";

/// Overrides the config folder, so tests and trial runs keep their own
/// connections.
pub const CONFIG_DIR_ENV: &str = "KRUST_CONFIG_DIR";

const FORMAT_VERSION: u32 = 1;

/// The folder that holds `connections.json`: `KRUST_CONFIG_DIR` when set,
/// otherwise `krust` in the OS config folder (`%APPDATA%\krust` on Windows).
pub fn config_dir() -> Option<PathBuf> {
    match env::var_os(CONFIG_DIR_ENV) {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => dirs::config_dir().map(|dir| dir.join("krust")),
    }
}

/// Saved connections: every field but the secrets goes to `connections.json`,
/// and each secret (password and optional SSH secret) goes to a [`SecretStore`].
pub struct ConnectionStore {
    file: PathBuf,
    secrets: Arc<dyn SecretStore>,
    connections: Vec<Connection>,
}

/// What a save does with a connection's saved secret (password or SSH secret).
#[derive(Clone, Debug)]
pub enum PasswordChange {
    Keep,
    Set(Secret),
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// No config folder: `KRUST_CONFIG_DIR` is unset and the OS has none.
    NoConfigDir,
    /// The connections file exists but krust cannot read it. The file is
    /// left as it is.
    Load {
        path: PathBuf,
        reason: String,
    },
    Save {
        path: PathBuf,
        reason: String,
    },
    Secret(SecretError),
    UnknownConnection(ConnectionId),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoConfigDir => write!(
                f,
                "no config folder: set {CONFIG_DIR_ENV} to the folder for {FILE_NAME}"
            ),
            Self::Load { path, reason } => {
                write!(f, "could not read {}: {reason}", path.display())
            }
            Self::Save { path, reason } => {
                write!(f, "could not save {}: {reason}", path.display())
            }
            Self::Secret(error) => error.fmt(f),
            Self::UnknownConnection(id) => {
                write!(f, "no saved connection has the id {}", id.as_str())
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<SecretError> for StoreError {
    fn from(error: SecretError) -> Self {
        Self::Secret(error)
    }
}

/// The JSON shape of `connections.json`.
#[derive(Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    connections: Vec<Connection>,
}

impl ConnectionStore {
    /// Opens the store in [`config_dir`] with passwords in the OS keychain.
    pub fn open_default() -> Result<Self, StoreError> {
        let dir = config_dir().ok_or(StoreError::NoConfigDir)?;
        Self::open(dir, Arc::new(Keychain))
    }

    /// Reads `connections.json` in `dir`. A missing file is an empty store;
    /// nothing is written until the first save.
    pub fn open(
        dir: impl Into<PathBuf>,
        secrets: Arc<dyn SecretStore>,
    ) -> Result<Self, StoreError> {
        let file = dir.into().join(FILE_NAME);
        let connections = match fs::read_to_string(&file) {
            Ok(text) => parse(&text).map_err(|reason| StoreError::Load {
                path: file.clone(),
                reason,
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(StoreError::Load {
                    path: file,
                    reason: error.to_string(),
                });
            }
        };
        Ok(Self {
            file,
            secrets,
            connections,
        })
    }

    /// The path of `connections.json`.
    pub fn path(&self) -> &Path {
        &self.file
    }

    /// Saved connections, in the order the user added them.
    pub fn list(&self) -> &[Connection] {
        &self.connections
    }

    pub fn get(&self, id: &ConnectionId) -> Option<&Connection> {
        self.connections
            .iter()
            .find(|connection| &connection.id == id)
    }

    /// An id that no saved connection uses.
    pub fn new_id(&self) -> ConnectionId {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        (nanos..)
            .map(|n| ConnectionId::new(format!("c{n:x}")))
            .find(|id| self.get(id).is_none())
            .expect("an unused id")
    }

    /// The saved password of a connection, from the secret store.
    pub fn password(&self, id: &ConnectionId) -> Result<Option<Secret>, StoreError> {
        Ok(self.secrets.get(&password_account(id))?)
    }

    /// The saved SSH password or key passphrase of a connection, from the
    /// secret store.
    pub fn ssh_secret(&self, id: &ConnectionId) -> Result<Option<Secret>, StoreError> {
        Ok(self.secrets.get(&ssh_secret_account(id))?)
    }

    /// Adds `connection`, or replaces the saved connection with the same id
    /// in its place.
    ///
    /// When SSH is disabled or uses the SSH agent, any saved SSH secret for
    /// this connection is automatically removed so stale credentials never
    /// linger in the secret store.
    pub fn save(
        &mut self,
        connection: Connection,
        password: PasswordChange,
        ssh_secret: PasswordChange,
    ) -> Result<(), StoreError> {
        let effective_ssh_secret = match connection.config.ssh() {
            None
            | Some(SshTunnel {
                auth: SshAuth::Agent,
                ..
            }) => &PasswordChange::Clear,
            Some(_) => &ssh_secret,
        };
        apply_secret(
            self.secrets.as_ref(),
            &password_account(&connection.id),
            &password,
        )?;
        apply_secret(
            self.secrets.as_ref(),
            &ssh_secret_account(&connection.id),
            effective_ssh_secret,
        )?;
        let mut connections = self.connections.clone();
        match connections
            .iter_mut()
            .find(|saved| saved.id == connection.id)
        {
            Some(saved) => *saved = connection,
            None => connections.push(connection),
        }
        self.write(connections)
    }

    /// Removes the connection from the file, then its secrets from the secret
    /// store.
    pub fn delete(&mut self, id: &ConnectionId) -> Result<(), StoreError> {
        if self.get(id).is_none() {
            return Err(StoreError::UnknownConnection(id.clone()));
        }
        let connections = self
            .connections
            .iter()
            .filter(|connection| &connection.id != id)
            .cloned()
            .collect();
        self.write(connections)?;
        let password = self.secrets.delete(&password_account(id));
        let ssh_secret = self.secrets.delete(&ssh_secret_account(id));
        password?;
        ssh_secret?;
        Ok(())
    }

    fn write(&mut self, connections: Vec<Connection>) -> Result<(), StoreError> {
        let file = StoreFile {
            version: FORMAT_VERSION,
            connections,
        };
        let json = serde_json::to_string_pretty(&file).expect("connections serialize to JSON");
        write_atomic(&self.file, json.as_bytes()).map_err(|error| StoreError::Save {
            path: self.file.clone(),
            reason: error.to_string(),
        })?;
        self.connections = file.connections;
        Ok(())
    }
}

fn password_account(id: &ConnectionId) -> String {
    format!("{}:password", id.as_str())
}

fn ssh_secret_account(id: &ConnectionId) -> String {
    format!("{}:ssh_secret", id.as_str())
}

fn apply_secret(
    secrets: &dyn SecretStore,
    account: &str,
    change: &PasswordChange,
) -> Result<(), SecretError> {
    match change {
        PasswordChange::Keep => Ok(()),
        PasswordChange::Set(secret) => secrets.set(account, secret),
        PasswordChange::Clear => secrets.delete(account),
    }
}

fn parse(text: &str) -> Result<Vec<Connection>, String> {
    let file: StoreFile = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if file.version != FORMAT_VERSION {
        return Err(format!(
            "the file has format version {}, and this krust reads version {FORMAT_VERSION}",
            file.version
        ));
    }
    let mut ids = HashSet::new();
    if let Some(duplicate) = file
        .connections
        .iter()
        .find(|connection| !ids.insert(&connection.id))
    {
        return Err(format!(
            "two connections have the id {}",
            duplicate.id.as_str()
        ));
    }
    Ok(file.connections)
}

/// Writes a temporary file next to `path`, then renames it over `path`, so a
/// crash leaves either the old file or the new one. A temporary file that a
/// crash left behind is overwritten by the next write.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("json.tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        connections::MemorySecrets,
        model::{ColorPreset, ConnectionConfig, SqlConfig, TlsMode},
    };

    fn postgres(id: &str, name: &str) -> Connection {
        Connection {
            id: ConnectionId::new(id),
            name: name.into(),
            color: ColorPreset::Blue,
            icon: "database".into(),
            production: false,
            config: ConnectionConfig::Postgres(SqlConfig {
                host: "127.0.0.1".into(),
                port: 15432,
                user: "krust".into(),
                database: Some("krust".into()),
                tls: TlsMode::Prefer,
                ca_file: None,
                ssh: None,
                shown_schemas: None,
            }),
        }
    }

    fn store(dir: &Path, secrets: &Arc<MemorySecrets>) -> ConnectionStore {
        ConnectionStore::open(dir, secrets.clone()).expect("open the store")
    }

    #[test]
    fn a_saved_connection_survives_a_reload_and_its_password_stays_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut first = store(dir.path(), &secrets);
        assert!(first.list().is_empty(), "a missing file is an empty store");
        let id = first.new_id();
        let connection = postgres(id.as_str(), "dev");
        first
            .save(
                connection.clone(),
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
            )
            .unwrap();

        let second = store(dir.path(), &secrets);
        assert_eq!(second.list(), [connection]);
        assert_eq!(second.password(&id).unwrap().unwrap().expose(), "krust-dev");
        let text = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(
            !text.contains("krust-dev"),
            "the password reached the file: {text}"
        );
        assert!(!dir.path().join("connections.json.tmp").exists());
    }

    #[test]
    fn saving_an_existing_id_replaces_it_in_place_and_keep_leaves_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut store = store(dir.path(), &secrets);
        store
            .save(
                postgres("a", "first"),
                PasswordChange::Set(Secret::new("one")),
                PasswordChange::Keep,
            )
            .unwrap();
        store
            .save(
                postgres("b", "second"),
                PasswordChange::Clear,
                PasswordChange::Keep,
            )
            .unwrap();
        store
            .save(
                postgres("a", "renamed"),
                PasswordChange::Keep,
                PasswordChange::Keep,
            )
            .unwrap();

        let names: Vec<_> = store.list().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["renamed", "second"]);
        let id = ConnectionId::new("a");
        assert_eq!(store.password(&id).unwrap().unwrap().expose(), "one");
        store
            .save(
                postgres("a", "renamed"),
                PasswordChange::Clear,
                PasswordChange::Keep,
            )
            .unwrap();
        assert_eq!(store.password(&id).unwrap(), None);
    }

    #[test]
    fn delete_removes_the_connection_and_its_password() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut store = store(dir.path(), &secrets);
        let id = ConnectionId::new("a");
        let mut connection = postgres("a", "dev");
        if let ConnectionConfig::Postgres(sql) = &mut connection.config {
            sql.ssh = Some(SshTunnel {
                host: "bastion.example.com".into(),
                port: 22,
                user: "ops".into(),
                auth: SshAuth::Password,
            });
        }
        store
            .save(
                connection,
                PasswordChange::Set(Secret::new("pw")),
                PasswordChange::Set(Secret::new("ssh-pw")),
            )
            .unwrap();
        assert_eq!(secrets.get("a:password").unwrap().unwrap().expose(), "pw");
        assert_eq!(
            secrets.get("a:ssh_secret").unwrap().unwrap().expose(),
            "ssh-pw"
        );
        store.delete(&id).unwrap();

        assert!(store.list().is_empty());
        assert_eq!(secrets.get("a:password").unwrap(), None);
        assert_eq!(secrets.get("a:ssh_secret").unwrap(), None);
        assert!(self::store(dir.path(), &secrets).list().is_empty());
        assert_eq!(store.delete(&id), Err(StoreError::UnknownConnection(id)));
    }

    #[test]
    fn ssh_secret_stays_out_of_file_and_clears_when_ssh_disabled_or_agent() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut store = store(dir.path(), &secrets);
        let id = ConnectionId::new("ssh-conn");

        let with_auth = |auth: Option<SshAuth>| {
            let mut connection = postgres(id.as_str(), "private-db");
            if let ConnectionConfig::Postgres(sql) = &mut connection.config {
                sql.ssh = auth.map(|auth| SshTunnel {
                    host: "bastion.example.com".into(),
                    port: 2222,
                    user: "ops".into(),
                    auth,
                });
            }
            connection
        };

        store
            .save(
                with_auth(Some(SshAuth::Password)),
                PasswordChange::Set(Secret::new("db-secret")),
                PasswordChange::Set(Secret::new("ssh-pass-secret")),
            )
            .unwrap();
        assert_eq!(
            store.ssh_secret(&id).unwrap().unwrap().expose(),
            "ssh-pass-secret"
        );
        assert_eq!(
            secrets
                .get("ssh-conn:ssh_secret")
                .unwrap()
                .unwrap()
                .expose(),
            "ssh-pass-secret"
        );
        let text = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(
            !text.contains("ssh-pass-secret"),
            "the SSH secret reached the file: {text}"
        );

        store
            .save(
                with_auth(Some(SshAuth::Password)),
                PasswordChange::Keep,
                PasswordChange::Keep,
            )
            .unwrap();
        assert_eq!(
            store.ssh_secret(&id).unwrap().unwrap().expose(),
            "ssh-pass-secret"
        );
        store
            .save(
                with_auth(Some(SshAuth::Password)),
                PasswordChange::Keep,
                PasswordChange::Clear,
            )
            .unwrap();
        assert_eq!(store.ssh_secret(&id).unwrap(), None);

        store
            .save(
                with_auth(Some(SshAuth::KeyFile {
                    path: PathBuf::from("~/.ssh/id_ed25519"),
                })),
                PasswordChange::Keep,
                PasswordChange::Set(Secret::new("key-passphrase")),
            )
            .unwrap();
        assert_eq!(
            store.ssh_secret(&id).unwrap().unwrap().expose(),
            "key-passphrase"
        );
        store
            .save(
                with_auth(Some(SshAuth::Agent)),
                PasswordChange::Keep,
                PasswordChange::Keep,
            )
            .unwrap();
        assert_eq!(store.ssh_secret(&id).unwrap(), None);
        assert_eq!(secrets.get("ssh-conn:ssh_secret").unwrap(), None);

        store
            .save(
                with_auth(Some(SshAuth::Password)),
                PasswordChange::Keep,
                PasswordChange::Set(Secret::new("ssh-again")),
            )
            .unwrap();
        assert_eq!(
            store.ssh_secret(&id).unwrap().unwrap().expose(),
            "ssh-again"
        );
        store
            .save(with_auth(None), PasswordChange::Keep, PasswordChange::Keep)
            .unwrap();
        assert_eq!(store.ssh_secret(&id).unwrap(), None);
        assert_eq!(secrets.get("ssh-conn:ssh_secret").unwrap(), None);

        store
            .save(
                with_auth(None),
                PasswordChange::Keep,
                PasswordChange::Set(Secret::new("should-not-store")),
            )
            .unwrap();
        assert_eq!(store.ssh_secret(&id).unwrap(), None);
        assert_eq!(secrets.get("ssh-conn:ssh_secret").unwrap(), None);
    }

    /// A `connections.json` as krust 0.1.0 wrote it, before "Databases to
    /// show".
    const FILE_0_1_0: &str = r#"{
  "version": 1,
  "connections": [
    {
      "id": "c18a1f2e3d4c5b6a",
      "name": "team-maria",
      "color": "teal",
      "icon": "database",
      "production": true,
      "config": {
        "kind": "mariadb",
        "host": "db.internal",
        "port": 3306,
        "user": "ops",
        "database": "shop",
        "tls": "prefer"
      }
    },
    {
      "id": "c18a1f2e3d4c5b6b",
      "name": "reporting",
      "color": "blue",
      "icon": "server",
      "production": false,
      "config": {
        "kind": "postgres",
        "host": "pg.internal",
        "port": 5432,
        "user": "krust",
        "tls": "verify-full",
        "ca_file": "/etc/ssl/team-ca.pem",
        "ssh": {
          "host": "bastion.example.com",
          "port": 22,
          "user": "ops",
          "auth": {
            "method": "agent"
          }
        }
      }
    },
    {
      "id": "c18a1f2e3d4c5b6c",
      "name": "cache",
      "color": "red",
      "icon": "layers",
      "production": false,
      "config": {
        "kind": "redis",
        "host": "127.0.0.1",
        "port": 6379,
        "database": 0,
        "tls": false
      }
    }
  ]
}"#;

    #[test]
    fn a_0_1_0_file_lists_every_schema_and_saves_back_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, FILE_0_1_0).unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut store = store(dir.path(), &secrets);

        let filters: Vec<_> = store
            .list()
            .iter()
            .filter_map(|connection| match &connection.config {
                ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) => {
                    Some(sql.shown_schemas.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(filters, [None, None], "both SQL connections list all");
        for connection in store.list().to_vec() {
            store
                .save(connection, PasswordChange::Keep, PasswordChange::Keep)
                .unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), FILE_0_1_0);
    }

    #[test]
    fn a_database_filter_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut connection = postgres("a", "team");
        if let ConnectionConfig::Postgres(sql) = &mut connection.config {
            sql.shown_schemas = Some(["shop".to_owned(), "billing".to_owned()].into());
        }
        store(dir.path(), &secrets)
            .save(
                connection.clone(),
                PasswordChange::Keep,
                PasswordChange::Keep,
            )
            .unwrap();

        let text = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            json["connections"][0]["config"]["shown_schemas"],
            serde_json::json!(["billing", "shop"])
        );
        assert_eq!(store(dir.path(), &secrets).list(), [connection]);
    }

    #[test]
    fn a_leftover_temporary_file_does_not_block_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("connections.json.tmp"), "half a write").unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut store = store(dir.path(), &secrets);
        store
            .save(
                postgres("a", "dev"),
                PasswordChange::Keep,
                PasswordChange::Keep,
            )
            .unwrap();
        assert_eq!(self::store(dir.path(), &secrets).list().len(), 1);
    }

    #[test]
    fn bad_files_fail_with_a_clear_error_and_stay_untouched() {
        let cases = [
            ("{ not json", "key must be a string at line 1 column 3"),
            (r#"{ "version": 1 }"#, "missing field `connections`"),
            (
                r#"{ "version": 2, "connections": [] }"#,
                "format version 2, and this krust reads version 1",
            ),
            (
                r#"{ "version": 1, "connections": [{ "id": "a", "name": "x" }] }"#,
                "missing field `color`",
            ),
            (
                r#"{ "version": 1, "connections": [
                    { "id": "a", "name": "x", "color": "blue", "icon": "database",
                      "config": { "kind": "oracle", "host": "h", "port": 1, "user": "u" } } ] }"#,
                "unknown variant `oracle`",
            ),
            (
                r#"{ "version": 1, "connections": [
                    { "id": "a", "name": "x", "color": "blue", "icon": "database",
                      "config": { "kind": "postgres", "host": "h", "port": 70000, "user": "u" } } ] }"#,
                "invalid value: integer `70000`",
            ),
            ("", "EOF while parsing a value at line 1 column 0"),
        ];
        for (text, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(FILE_NAME);
            fs::write(&path, text).unwrap();
            let error = ConnectionStore::open(dir.path(), Arc::new(MemorySecrets::default()))
                .err()
                .unwrap_or_else(|| panic!("{text:?} loaded"));
            let message = error.to_string();
            assert!(
                matches!(&error, StoreError::Load { path: p, .. } if p == &path),
                "{error:?}"
            );
            assert!(message.contains(expected), "{text:?}: {message}");
            assert!(message.contains(&path.display().to_string()), "{message}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn duplicate_ids_are_a_load_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = StoreFile {
            version: 1,
            connections: vec![postgres("a", "one"), postgres("a", "two")],
        };
        fs::write(
            dir.path().join(FILE_NAME),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
        let error = ConnectionStore::open(dir.path(), Arc::new(MemorySecrets::default()))
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("two connections have the id a"),
            "{error}"
        );
    }

    #[test]
    fn new_ids_are_unique() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let mut store = store(dir.path(), &secrets);
        for name in ["a", "b", "c"] {
            let id = store.new_id();
            store
                .save(
                    postgres(id.as_str(), name),
                    PasswordChange::Keep,
                    PasswordChange::Keep,
                )
                .unwrap();
        }
        let ids: HashSet<_> = store.list().iter().map(|c| c.id.clone()).collect();
        assert_eq!(ids.len(), 3);
    }
}
