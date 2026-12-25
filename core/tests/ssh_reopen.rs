//! A tunnel whose SSH session the bastion ends opens a new one, so the SQL
//! sessions behind it reconnect (F10), against `bastion` and `pg_private` in
//! `dev/compose.yaml`.
//!
//! The test ends every `krust` SSH session on the bastion. It lives in its own
//! test binary because cargo runs test binaries one at a time, so the
//! `ssh_tunnel` tests never lose their sessions to it.
//!
//! The live test runs when `KRUST_LIVE=1`. Without it it prints "skipped" and
//! passes.

use std::{env, process::Command, sync::Arc, time::Duration};

use krust_core::{
    connections::{ConnectError, Connected, Session, connect},
    model::{Cell, ConnectionConfig, Secret, SqlConfig, SshAuth, SshTunnel, TlsMode},
    sql::{Outcome, SqlDriver},
    ssh::{KnownHosts, SshError},
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

fn config() -> ConnectionConfig {
    ConnectionConfig::Postgres(SqlConfig {
        host: "pg_private".into(),
        port: 5432,
        user: "krust".into(),
        database: Some("krust".into()),
        tls: TlsMode::Prefer,
        ca_file: None,
        ssh: Some(SshTunnel {
            host: "127.0.0.1".into(),
            port: 12222,
            user: "krust".into(),
            auth: SshAuth::Password,
        }),
        shown_schemas: None,
    })
}

fn password() -> Secret {
    Secret::new("krust-dev")
}

/// Connects the way the app does, trusting the bastion's host key first.
async fn connect_through_bastion(known_hosts: &KnownHosts) -> Connected {
    let err = connect(
        &config(),
        Some(&password()),
        Some(&password()),
        Some(known_hosts),
    )
    .await
    .err()
    .expect("the first connection should report an unknown host key");
    let ConnectError::Ssh(SshError::UnknownHostKey(key)) = err else {
        panic!("expected UnknownHostKey, got {err:?}");
    };
    known_hosts.trust(&key).unwrap();
    connect(
        &config(),
        Some(&password()),
        Some(&password()),
        Some(known_hosts),
    )
    .await
    .expect("connect to pg_private through the bastion")
}

/// Ends every `krust` SSH session on the dev bastion, as when `sshd` or the
/// network drops them, with `podman` or `docker`. The bastion's own `sshd`
/// keeps listening. OpenSSH 9.8 and later name a session's processes
/// `sshd-session: krust …`, older versions `sshd: krust …`.
fn end_ssh_sessions() {
    for runtime in ["podman", "docker"] {
        let Ok(output) = Command::new(runtime)
            .args([
                "exec",
                "krust-dev-bastion-1",
                "pkill",
                "-f",
                "sshd(-session)?: krust",
            ])
            .output()
        else {
            continue;
        };
        if output.status.success() {
            return;
        }
    }
    panic!("could not end the SSH sessions in krust-dev-bastion-1 with podman or docker");
}

fn sql(connected: &Connected) -> Arc<dyn SqlDriver> {
    match &connected.session {
        Session::Sql(driver) => driver.clone(),
        Session::Redis(_) | Session::S3(_) => unreachable!(),
    }
}

async fn count_type_matrix(driver: &dyn SqlDriver) -> String {
    let outcomes = driver
        .execute("SELECT count(*) FROM type_matrix")
        .await
        .unwrap();
    let Some(Outcome::Rows(rows)) = outcomes.first() else {
        panic!("expected rows, got {outcomes:?}");
    };
    match &rows.row(0)[0] {
        Cell::Text(text) => text.clone(),
        other => panic!("unexpected cell {other:?}"),
    }
}

#[tokio::test]
async fn sessions_behind_a_killed_ssh_session_reconnect_through_the_same_tunnel() {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = KnownHosts::new(dir.path().join("known_hosts"));
    let connected = connect_through_bastion(&known_hosts).await;
    let shared = sql(&connected);
    let editor = connected
        .open_sql_driver(&config(), Some(&password()))
        .await
        .unwrap();
    assert_eq!(count_type_matrix(&*editor.driver()).await, "3");

    end_ssh_sessions();
    // Give the bastion a moment to close the sockets.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The tree, an editor tab and a new editor tab all reconnect at once, as
    // after a laptop wakes up. Each opens a new connection to the tunnel's
    // local port, which forwards it over a new SSH session.
    let (config, password) = (config(), password());
    let (tables, editor_count, new_tab) = tokio::join!(
        shared.tables("public"),
        async { count_type_matrix(&*editor.driver()).await },
        connected.open_sql_driver(&config, Some(&password)),
    );
    let tables = tables.expect("the tree reads again after the SSH session dropped");
    assert!(
        tables.iter().any(|table| table.name == "type_matrix"),
        "expected type_matrix in {tables:?}"
    );
    assert_eq!(editor_count, "3");
    assert_eq!(editor.reconnects(), 1);
    let new_tab = new_tab.expect("a new editor tab opens after the SSH session dropped");
    assert_eq!(count_type_matrix(&*new_tab.driver()).await, "3");
}
