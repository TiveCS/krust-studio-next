use std::{
    env, fs,
    net::SocketAddr,
    time::{Duration, Instant},
};

use krust_core::{
    connections::{ConnectError, Session, connect},
    model::{Cell, ConnectionConfig, Secret, SqlConfig, SshAuth, SshTunnel, TlsMode},
    sql::Outcome,
    ssh::{KnownHosts, SshError},
};
use tokio::net::TcpStream;

const OTHER_ED25519_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF";

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

fn bastion_ssh() -> SshTunnel {
    SshTunnel {
        host: "127.0.0.1".into(),
        port: 12222,
        user: "krust".into(),
        auth: SshAuth::Password,
    }
}

async fn assert_tunnel_closed(addr: SocketAddr) {
    tokio::task::yield_now().await;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if TcpStream::connect(addr).await.is_err() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "local tunnel port {addr} remained open after dropping Connected"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn postgres_over_ssh_bastion_reaches_pg_private_and_checks_known_hosts() {
    if !live() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let known_hosts = KnownHosts::new(dir.path().join("known_hosts"));
    let config = ConnectionConfig::Postgres(SqlConfig {
        host: "pg_private".into(),
        port: 5432,
        user: "krust".into(),
        database: Some("krust".into()),
        tls: TlsMode::Prefer,
        ca_file: None,
        ssh: Some(bastion_ssh()),
        shown_schemas: None,
    });
    let db_pw = Secret::new("krust-dev");
    let ssh_pw = Secret::new("krust-dev");

    let err = connect(&config, Some(&db_pw), Some(&ssh_pw), Some(&known_hosts))
        .await
        .err()
        .expect("first connection should report UnknownHostKey");
    let ConnectError::Ssh(SshError::UnknownHostKey(key)) = err else {
        panic!("expected UnknownHostKey, got {err:?}");
    };
    assert_eq!(key.host, "127.0.0.1");
    assert_eq!(key.port, 12222);
    assert!(
        key.fingerprint.starts_with("SHA256:"),
        "unexpected fingerprint: {}",
        key.fingerprint
    );

    known_hosts.trust(&key).unwrap();
    let connected = connect(&config, Some(&db_pw), Some(&ssh_pw), Some(&known_hosts))
        .await
        .expect("connect to pg_private over SSH tunnel");
    assert!(
        connected.server.starts_with("PostgreSQL 17"),
        "unexpected server: {}",
        connected.server
    );
    let tunnel_addr = connected.tunnel_addr().expect("session should hold tunnel");

    let Session::Sql(driver) = &connected.session else {
        panic!("expected a SQL session");
    };
    let tables: Vec<String> = driver
        .tables("public")
        .await
        .unwrap()
        .into_iter()
        .map(|table| table.name)
        .collect();
    assert!(
        tables.iter().any(|name| name == "type_matrix"),
        "expected type_matrix in {tables:?}"
    );
    let outcomes = driver
        .execute("SELECT count(*) FROM type_matrix")
        .await
        .unwrap();
    let Some(Outcome::Rows(rows)) = outcomes.first() else {
        panic!("expected row outcome, got {outcomes:?}");
    };
    assert_eq!(rows.row(0)[0], Cell::Text("3".into()));

    drop(connected);
    assert_tunnel_closed(tunnel_addr).await;

    assert_ne!(key.openssh_key, OTHER_ED25519_KEY);
    fs::write(
        known_hosts.path(),
        format!("[127.0.0.1]:12222 {OTHER_ED25519_KEY}\n"),
    )
    .unwrap();
    let err = connect(&config, Some(&db_pw), Some(&ssh_pw), Some(&known_hosts))
        .await
        .err()
        .expect("changed host key should fail");
    assert!(
        matches!(
            &err,
            ConnectError::Ssh(SshError::HostKeyChanged { host, port, line, .. })
                if host == "127.0.0.1" && *port == 12222 && *line == 1
        ),
        "expected HostKeyChanged, got {err:?}"
    );
}

#[tokio::test]
async fn mariadb_over_ssh_bastion_reaches_mariadb_or_checks_auth_failure() {
    if !live() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let known_hosts = KnownHosts::new(dir.path().join("known_hosts"));
    let config = ConnectionConfig::MariaDb(SqlConfig {
        host: "mariadb".into(),
        port: 3306,
        user: "krust".into(),
        database: Some("krust".into()),
        tls: TlsMode::Prefer,
        ca_file: None,
        ssh: Some(bastion_ssh()),
        shown_schemas: None,
    });
    let db_pw = Secret::new("krust-dev");
    let wrong_ssh_pw = Secret::new("wrong-ssh-password");
    let ssh_pw = Secret::new("krust-dev");

    let err = connect(
        &config,
        Some(&db_pw),
        Some(&wrong_ssh_pw),
        Some(&known_hosts),
    )
    .await
    .err()
    .expect("first connection should report UnknownHostKey");
    let ConnectError::Ssh(SshError::UnknownHostKey(key)) = err else {
        panic!("expected UnknownHostKey, got {err:?}");
    };
    known_hosts.trust(&key).unwrap();

    let err = connect(
        &config,
        Some(&db_pw),
        Some(&wrong_ssh_pw),
        Some(&known_hosts),
    )
    .await
    .err()
    .expect("wrong SSH password should fail");
    assert!(
        matches!(err, ConnectError::Ssh(SshError::AuthFailed(_))),
        "expected AuthFailed, got {err:?}"
    );

    let connected = connect(&config, Some(&db_pw), Some(&ssh_pw), Some(&known_hosts))
        .await
        .expect("connect to mariadb over SSH tunnel");
    assert!(
        connected.server.starts_with("MariaDB 11."),
        "unexpected server: {}",
        connected.server
    );
    let tunnel_addr = connected.tunnel_addr().expect("session should hold tunnel");
    let Session::Sql(driver) = &connected.session else {
        panic!("expected a SQL session");
    };
    assert_eq!(driver.schemas().await.unwrap(), ["krust"]);

    drop(connected);
    assert_tunnel_closed(tunnel_addr).await;
}
