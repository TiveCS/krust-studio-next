//! Saved connections end to end: save to the store, reload from disk, and
//! open a session from what the store kept.
//!
//! The live test runs when `KRUST_LIVE=1`, against the dev Postgres in
//! `dev/compose.yaml`.

use std::{env, sync::Arc};

use krust_core::{
    connections::{ConnectError, ConnectionStore, MemorySecrets, PasswordChange, Session, connect},
    model::{
        ColorPreset, Connection, ConnectionConfig, RedisConfig, Secret, SqlConfig, SshAuth,
        SshTunnel, StoreKind, TlsMode,
    },
};

fn dev_postgres() -> SqlConfig {
    SqlConfig {
        host: "127.0.0.1".into(),
        port: 15432,
        user: "krust".into(),
        database: Some("krust".into()),
        tls: TlsMode::Prefer,
        ssh: None,
    }
}

#[tokio::test]
async fn stores_krust_cannot_open_yet_say_so_instead_of_connecting() {
    let mariadb = ConnectionConfig::MariaDb(dev_postgres());
    let redis = ConnectionConfig::Redis(RedisConfig {
        host: "127.0.0.1".into(),
        port: 16379,
        username: None,
        database: 0,
        tls: false,
        ssh: None,
    });
    for (config, kind) in [(mariadb, StoreKind::MariaDb), (redis, StoreKind::Redis)] {
        let error = connect(&config, None).await.err().unwrap();
        assert_eq!(error, ConnectError::ComingSoon(kind));
        assert!(error.to_string().starts_with("Coming soon"), "{error}");
    }

    // A tunnel that is not built yet must not turn into a direct connection.
    let mut tunneled = dev_postgres();
    tunneled.ssh = Some(SshTunnel {
        host: "127.0.0.1".into(),
        port: 12222,
        user: "krust".into(),
        auth: SshAuth::Password,
    });
    let error = connect(&ConnectionConfig::Postgres(tunneled), None)
        .await
        .err()
        .unwrap();
    assert_eq!(error, ConnectError::SshComingSoon);
}

#[tokio::test]
async fn a_saved_postgres_connection_reopens_from_disk_and_lists_its_tables() {
    if !env::var("KRUST_LIVE").is_ok_and(|value| value == "1") {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    let mut store = ConnectionStore::open(dir.path(), secrets.clone()).unwrap();
    let id = store.new_id();
    store
        .save(
            Connection {
                id: id.clone(),
                name: "krust-dev".into(),
                color: ColorPreset::Blue,
                icon: "database".into(),
                production: false,
                config: ConnectionConfig::Postgres(dev_postgres()),
            },
            PasswordChange::Set(Secret::new("krust-dev")),
        )
        .unwrap();
    drop(store);

    let store = ConnectionStore::open(dir.path(), secrets).unwrap();
    let saved = store.get(&id).expect("the connection reloads");
    let password = store.password(&id).unwrap();
    let connected = connect(&saved.config, password.as_ref())
        .await
        .expect("connect with the saved password");
    assert!(
        connected.server.starts_with("PostgreSQL 17"),
        "{}",
        connected.server
    );

    let Session::Sql(driver) = connected.session;
    let tables: Vec<String> = driver
        .tables("public")
        .await
        .unwrap()
        .into_iter()
        .map(|table| table.name)
        .collect();
    for expected in ["big_table", "type_matrix"] {
        assert!(tables.iter().any(|name| name == expected), "{tables:?}");
    }
}
