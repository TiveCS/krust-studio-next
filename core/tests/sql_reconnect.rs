//! A SQL session whose connection the server drops opens it again (F10),
//! against the stores in `dev/compose.yaml`.
//!
//! Each test opens a session the way the app does, asks the server for the
//! session's id, and ends that session from a second connection, as an
//! administrator, an idle timeout or a restart would.
//!
//! The live tests run when `KRUST_LIVE=1`. Without it they print "skipped"
//! and pass.

use std::{env, time::Duration};

use krust_core::{
    connections::{Connected, QuerySession, Session, connect},
    model::{Cell, ConnectionConfig, Secret, SqlConfig, TlsMode},
    sql::{Outcome, SqlDriver, SqlError},
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

#[derive(Clone, Copy, Debug)]
enum Store {
    Postgres,
    MariaDb,
}

impl Store {
    fn config(self) -> ConnectionConfig {
        let sql = SqlConfig {
            host: "127.0.0.1".into(),
            port: match self {
                Self::Postgres => 15432,
                Self::MariaDb => 13306,
            },
            user: "krust".into(),
            database: Some("krust".into()),
            tls: TlsMode::Disable,
            ca_file: None,
            ssh: None,
            shown_schemas: None,
        };
        match self {
            Self::Postgres => ConnectionConfig::Postgres(sql),
            Self::MariaDb => ConnectionConfig::MariaDb(sql),
        }
    }

    async fn connect(self) -> Connected {
        connect(&self.config(), Some(&password()), None, None)
            .await
            .unwrap_or_else(|error| panic!("connect to the dev {self:?}: {error}"))
    }

    async fn editor_session(self, connected: &Connected) -> QuerySession {
        connected
            .open_sql_driver(&self.config(), Some(&password()))
            .await
            .unwrap()
    }

    fn session_id_sql(self) -> &'static str {
        match self {
            Self::Postgres => "SELECT pg_backend_pid()",
            Self::MariaDb => "SELECT CONNECTION_ID()",
        }
    }

    fn kill_sql(self, id: &str) -> String {
        match self {
            Self::Postgres => format!("SELECT pg_terminate_backend({id})"),
            Self::MariaDb => format!("KILL CONNECTION {id}"),
        }
    }

    /// Ends the server session that `driver` runs on, from another session.
    async fn drop_session(self, killer: &dyn SqlDriver, driver: &dyn SqlDriver) -> String {
        let id = first_cell(&driver.execute(self.session_id_sql()).await.unwrap());
        killer.execute(&self.kill_sql(&id)).await.unwrap();
        // Give the server a moment to close the socket.
        tokio::time::sleep(Duration::from_millis(300)).await;
        id
    }
}

fn password() -> Secret {
    Secret::new("krust-dev")
}

fn sql(connected: &Connected) -> std::sync::Arc<dyn SqlDriver> {
    match &connected.session {
        Session::Sql(driver) => driver.clone(),
        Session::Redis(_) | Session::S3(_) => unreachable!(),
    }
}

fn first_cell(outcomes: &[Outcome]) -> String {
    let Some(Outcome::Rows(rows)) = outcomes.last() else {
        panic!("expected rows, got {outcomes:?}");
    };
    match &rows.row(0)[0] {
        Cell::Text(text) => text.clone(),
        other => panic!("unexpected cell {other:?}"),
    }
}

async fn a_dropped_editor_session_runs_the_next_statement_on_a_new_one(store: Store) {
    let connected = store.connect().await;
    let killer = store.editor_session(&connected).await.driver();
    let editor = store.editor_session(&connected).await;
    let driver = editor.driver();

    let old = store.drop_session(&*killer, &*driver).await;
    // A write goes first: the ping before it finds the dead session, so it
    // runs once, on the new one.
    let table = format!("f10_scratch_{}", std::process::id());
    driver
        .execute(&format!("CREATE TABLE {table} (id INT)"))
        .await
        .unwrap_or_else(|error| panic!("{store:?}: the write after a drop failed: {error}"));
    assert_eq!(editor.reconnects(), 1);
    let new = first_cell(&driver.execute(store.session_id_sql()).await.unwrap());
    assert_ne!(old, new, "{store:?}: the statement ran on a new session");
    driver
        .execute(&format!("DROP TABLE {table}"))
        .await
        .unwrap();
    assert_eq!(editor.reconnects(), 1);
}

async fn the_shared_session_reads_again_after_a_drop(store: Store) {
    let connected = store.connect().await;
    let killer = store.editor_session(&connected).await.driver();
    let shared = sql(&connected);

    store.drop_session(&*killer, &*shared).await;
    let schemas = shared
        .schemas()
        .await
        .unwrap_or_else(|error| panic!("{store:?}: the read after a drop failed: {error}"));
    assert!(!schemas.is_empty());
}

async fn the_schema_chosen_in_the_editor_is_chosen_again(store: Store) {
    let connected = store.connect().await;
    let killer = store.editor_session(&connected).await.driver();
    let editor = store.editor_session(&connected).await;
    let driver = editor.driver();
    let (chosen, current) = match store {
        Store::Postgres => ("information_schema", "SELECT current_schema()"),
        Store::MariaDb => ("information_schema", "SELECT DATABASE()"),
    };
    driver.use_schema(chosen).await.unwrap();

    store.drop_session(&*killer, &*driver).await;
    let after = first_cell(&driver.execute(current).await.unwrap());
    assert_eq!(after, chosen, "{store:?}");
    assert_eq!(editor.reconnects(), 1);
}

async fn a_statement_cut_off_mid_run_is_reported_and_not_run_again(store: Store) {
    let connected = store.connect().await;
    let killer = store.editor_session(&connected).await.driver();
    let editor = store.editor_session(&connected).await;
    let driver = editor.driver();
    let id = first_cell(&driver.execute(store.session_id_sql()).await.unwrap());

    let sleep = match store {
        Store::Postgres => "DO $$ BEGIN PERFORM pg_sleep(5); END $$",
        Store::MariaDb => "DO SLEEP(5)",
    };
    let running = {
        let driver = driver.clone();
        tokio::spawn(async move { driver.execute(sleep).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    killer.execute(&store.kill_sql(&id)).await.unwrap();

    let error = running.await.unwrap().unwrap_err();
    let SqlError::Connection(message) = &error else {
        panic!("{store:?}: expected a connection error, got {error:?}");
    };
    assert!(message.contains("may not have run"), "{store:?}: {message}");
    assert_eq!(editor.reconnects(), 1, "{store:?}");
    assert_ne!(
        first_cell(&driver.execute(store.session_id_sql()).await.unwrap()),
        id
    );
}

macro_rules! live_tests {
    ($store:ident, $($test:ident),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $test() {
                if super::live() {
                    super::$test(super::Store::$store).await;
                }
            }
        )*
    };
}

mod postgres {
    live_tests!(
        Postgres,
        a_dropped_editor_session_runs_the_next_statement_on_a_new_one,
        the_shared_session_reads_again_after_a_drop,
        the_schema_chosen_in_the_editor_is_chosen_again,
        a_statement_cut_off_mid_run_is_reported_and_not_run_again,
    );
}

mod mariadb {
    live_tests!(
        MariaDb,
        a_dropped_editor_session_runs_the_next_statement_on_a_new_one,
        the_shared_session_reads_again_after_a_drop,
        the_schema_chosen_in_the_editor_is_chosen_again,
        a_statement_cut_off_mid_run_is_reported_and_not_run_again,
    );
}
