//! Saved connections end to end: save to the store, reload from disk, and
//! open a session from what the store kept.
//!
//! The live test runs when `KRUST_LIVE=1`, against the dev Postgres in
//! `dev/compose.yaml`.

use std::{env, sync::Arc};

use krust_core::{
    connections::{ConnectionStore, MemorySecrets, PasswordChange, Session, connect},
    model::{
        ColorPreset, Connection, ConnectionConfig, RedisConfig, Secret, SqlConfig, TlsMode,
    },
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

fn dev_postgres() -> SqlConfig {
    SqlConfig {
        host: "127.0.0.1".into(),
        port: 15432,
        user: "krust".into(),
        database: Some("krust".into()),
        tls: TlsMode::Prefer,
        ca_file: None,
        ssh: None,
        shown_schemas: None,
    }
}

#[tokio::test]
async fn a_saved_postgres_connection_reopens_from_disk_and_lists_its_tables() {
    if !live() {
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
            PasswordChange::Keep,
        )
        .unwrap();
    drop(store);

    let store = ConnectionStore::open(dir.path(), secrets).unwrap();
    let saved = store.get(&id).expect("the connection reloads");
    let password = store.password(&id).unwrap();
    let connected = connect(&saved.config, password.as_ref(), None, None)
        .await
        .expect("connect with the saved password");
    assert!(
        connected.server.starts_with("PostgreSQL 17"),
        "{}",
        connected.server
    );

    let Session::Sql(driver) = connected.session else {
        panic!("expected a SQL session");
    };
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

#[tokio::test]
async fn a_mariadb_connection_opens_and_names_the_server() {
    if !live() {
        return;
    }
    let config = ConnectionConfig::MariaDb(SqlConfig {
        port: 13306,
        ..dev_postgres()
    });
    let connected = connect(&config, Some(&Secret::new("krust-dev")), None, None)
        .await
        .expect("connect to the dev MariaDB");
    assert!(
        connected.server.starts_with("MariaDB 11."),
        "{}",
        connected.server
    );
    let Session::Sql(driver) = connected.session else {
        panic!("expected a SQL session");
    };
    assert_eq!(driver.schemas().await.unwrap(), ["krust"]);
}

#[tokio::test]
async fn a_redis_connection_opens_and_names_the_server() {
    if !live() {
        return;
    }
    let config = ConnectionConfig::Redis(RedisConfig {
        host: "127.0.0.1".into(),
        port: 16379,
        username: None,
        database: 0,
        tls: false,
        ssh: None,
    });
    let connected = connect(&config, Some(&Secret::new("krust-dev")), None, None)
        .await
        .expect("connect to the dev Redis");
    assert!(
        connected.server.starts_with("Redis 7."),
        "{}",
        connected.server
    );
    let Session::Redis(driver) = connected.session else {
        panic!("expected a Redis session");
    };
    let reply = driver.run_command("PING").await.unwrap();
    assert!(!reply.is_error);
    assert_eq!(reply.text, "PONG");
}
