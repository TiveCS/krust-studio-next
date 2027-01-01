//! Opens the real main window over a connection store in a temporary folder,
//! with passwords in memory.
#![allow(dead_code)]

use std::{
    future::Future,
    path::Path,
    pin::pin,
    sync::{Arc, mpsc},
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, SharedString, Task, TestAppContext,
    VisualTestContext, Window, test::TestWindowExt as _,
};
use krust_core::{
    connections::{ConnectionStore, MemorySecrets, PasswordChange},
    model::{
        Cell, ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, SqlConfig, TlsMode,
    },
    sql::{Outcome, SqlDriver, SqlError, TableRef, mariadb::MariaDbDriver, postgres::PgDriver},
    ssh::KnownHosts,
};

/// A SQL store in `dev/compose.yaml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Postgres,
    MariaDb,
}

impl Store {
    pub fn config(self) -> ConnectionConfig {
        match self {
            Self::Postgres => ConnectionConfig::Postgres(dev_postgres()),
            Self::MariaDb => ConnectionConfig::MariaDb(SqlConfig {
                port: 13306,
                ..dev_postgres()
            }),
        }
    }

    /// The schema that holds the seed tables: on MariaDB, the database.
    pub fn schema(self) -> &'static str {
        match self {
            Self::Postgres => "public",
            Self::MariaDb => "krust",
        }
    }

    /// A session of its own, outside the app.
    pub fn driver(self) -> Arc<dyn SqlDriver> {
        let password = Secret::new("krust-dev");
        let driver: Result<Arc<dyn SqlDriver>, SqlError> = match self.config() {
            ConnectionConfig::Postgres(config) => block(async move {
                let driver = PgDriver::connect(&config, Some(&password)).await?;
                Ok(Arc::new(driver) as Arc<dyn SqlDriver>)
            }),
            ConnectionConfig::MariaDb(config) => block(async move {
                let driver = MariaDbDriver::connect(&config, Some(&password)).await?;
                Ok(Arc::new(driver) as Arc<dyn SqlDriver>)
            }),
            other => unreachable!("{other:?} is not a SQL store"),
        };
        driver.unwrap_or_else(|error| panic!("connect to the dev {self:?}: {error}"))
    }
}

pub struct Fixture {
    pub window: AnyWindowHandle,
    pub shell: Entity<app::shell::Shell>,
    pub state: app::AppState,
    pub secrets: Arc<MemorySecrets>,
    pub known_hosts: KnownHosts,
}

/// Opens the main window on the store in `dir`.
pub fn open(cx: &mut TestAppContext, dir: &Path) -> Fixture {
    // Driver calls run on the core tokio runtime and wake GPUI tasks from its
    // threads; without this the test scheduler reports them as nondeterminism.
    cx.executor().allow_parking();
    cx.update(|cx| {
        app::init(cx);
        cx.set_reduce_motion(true);
    });
    let secrets = Arc::new(MemorySecrets::default());
    let store = ConnectionStore::open(dir, secrets.clone());
    let known_hosts = KnownHosts::new(dir.join("known_hosts"));
    let state = cx.update(|cx| app::AppState::with_known_hosts(store, known_hosts.clone(), cx));
    let opening = cx.update({
        let state = state.clone();
        |cx| app::open_main_window(state, cx)
    });
    cx.run_until_parked();
    let (window, shell) = finished(opening).expect("the main window opens");
    // As with a screen reader connected. GPUI then builds the accessibility
    // tree, and panics when two elements on screen have the same id.
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    Fixture {
        window,
        shell,
        state,
        secrets,
        known_hosts,
    }
}

/// The output of a task that `run_until_parked` has already driven to the end.
pub fn finished<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

/// Runs the app until `ready` holds, waiting in real time: driver calls run
/// on the core tokio runtime, outside the test executor's clock.
#[track_caller]
pub fn settle(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    timeout: Duration,
    mut ready: impl FnMut(&mut Window, &mut App) -> bool,
) {
    let started = Instant::now();
    loop {
        cx.run_until_parked();
        let done = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                ready(window, cx)
            })
            .expect("the window is open");
        if done {
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "the condition did not hold within {timeout:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn live() -> bool {
    let live = std::env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("live part skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

/// How long a live test waits for the dev stack.
pub const LIVE_WAIT: Duration = Duration::from_secs(20);

pub fn cell_id(row: usize, col: usize) -> ElementId {
    ElementId::from(("table-cell", ((row as u64) << 32) | col as u64))
}

/// The text a cell shows, when it is on screen.
pub fn cell(window: &Window, row: usize, col: usize) -> Option<String> {
    window
        .try_find(cell_id(row, col))
        .and_then(|cell| cell.label().map(str::to_owned))
}

pub fn label(window: &Window, id: impl Into<ElementId>) -> String {
    window
        .try_find(id)
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

/// Saves a connection to a dev store, with its password.
pub fn save_connection(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    id: &str,
    name: &str,
    config: ConnectionConfig,
) {
    let icon = match &config {
        ConnectionConfig::Redis(_) => "layers",
        _ => "database",
    };
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new(id),
                    name: name.into(),
                    color: ColorPreset::Blue,
                    icon: icon.into(),
                    production: false,
                    config,
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
}

/// Puts the password of connection `id` back after a restart. Tests keep
/// the keychain in memory.
pub fn keep_password(cx: &mut TestAppContext, fixture: &Fixture, id: &ConnectionId) {
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            let connection = connections
                .get(id)
                .cloned()
                .expect("connections.json keeps the connection");
            connections.save(
                connection,
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
}

/// Opens the main window with a connection to the dev Postgres, connects,
/// and opens `table` from the object tree.
pub fn open_table(cx: &mut TestAppContext, dir: &Path, table: &str) -> AnyWindowHandle {
    open_table_in(cx, dir, Store::Postgres, table, false)
}

/// [`open_table`] on a connection that is Production or not.
pub fn open_table_on(
    cx: &mut TestAppContext,
    dir: &Path,
    table: &str,
    production: bool,
) -> AnyWindowHandle {
    open_table_in(cx, dir, Store::Postgres, table, production)
}

/// [`open_table`] on `store`, on a connection that is Production or not.
pub fn open_table_in(
    cx: &mut TestAppContext,
    dir: &Path,
    store: Store,
    table: &str,
    production: bool,
) -> AnyWindowHandle {
    open_table_fixture(cx, dir, store, table, production).window
}

/// [`open_table_in`], returning the whole fixture.
pub fn open_table_fixture(
    cx: &mut TestAppContext,
    dir: &Path,
    store: Store,
    table: &str,
    production: bool,
) -> Fixture {
    let fixture = open(cx, dir);
    let window = fixture.window;
    let id = ConnectionId::new("c-local-dev");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "local-dev".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production,
                    config: store.config(),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-local-dev", cx);
    })
    .unwrap();
    let item = ElementId::from(SharedString::from(format!(
        "table:{}.{table}",
        store.schema()
    )));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(item.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| window.click(item, cx))
        .unwrap();
    // A cell has a label once its page has loaded.
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 1).is_some()
    });
    fixture
}

pub fn dev_postgres() -> SqlConfig {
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

/// Runs `future` on the core tokio runtime and waits for it.
pub fn block<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    krust_core::spawn(async move {
        done.send(future.await).ok();
    });
    result.recv().expect("the core runtime ran the future")
}

/// A table that a test creates on a dev store and drops when it ends, so
/// the seed tables stay as seeded. Queries go through a connection of their
/// own, not through the app.
pub struct Scratch {
    pub name: String,
    table: TableRef,
    driver: Arc<dyn SqlDriver>,
}

impl Scratch {
    /// Creates `public.<prefix>_<unique>` on the dev Postgres with `columns`,
    /// then runs `setup`, where `{table}` stands for the quoted table name.
    pub fn create(prefix: &str, columns: &str, setup: &str) -> Self {
        Self::create_in(Store::Postgres, prefix, columns, setup)
    }

    /// [`Scratch::create`] in the seed schema of `store`.
    pub fn create_in(store: Store, prefix: &str, columns: &str, setup: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let name = format!("{prefix}_{}_{unique}", std::process::id());
        let scratch = Self {
            table: TableRef::new(store.schema(), &name),
            name,
            driver: store.driver(),
        };
        scratch.run(&format!("CREATE TABLE {{table}} ({columns})"));
        if !setup.is_empty() {
            scratch.run(setup);
        }
        scratch
    }

    fn quoted(&self) -> String {
        self.driver.dialect().quote_table(&self.table)
    }

    pub fn run(&self, sql: &str) -> Vec<Outcome> {
        let sql = sql.replace("{table}", &self.quoted());
        let driver = self.driver.clone();
        block(async move { driver.execute(&sql).await }).expect("the statement runs")
    }

    /// The rows of `SELECT <columns> FROM {table} ORDER BY <order>`, with
    /// `NULL` as `None`.
    pub fn rows(&self, columns: &str, order: &str) -> Vec<Vec<Option<String>>> {
        let outcomes = self.run(&format!("SELECT {columns} FROM {{table}} ORDER BY {order}"));
        let Some(Outcome::Rows(rows)) = outcomes.into_iter().next() else {
            panic!("the query returned no rows");
        };
        rows.rows()
            .map(|row| {
                row.iter()
                    .map(|cell| match cell {
                        Cell::Null => None,
                        Cell::Text(text) => Some(text.clone()),
                        Cell::Bytes { .. } => Some("<bytes>".into()),
                    })
                    .collect()
            })
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let sql = format!("DROP TABLE IF EXISTS {}", self.quoted());
        let driver = self.driver.clone();
        if let Err(error) = block(async move { driver.execute(&sql).await }) {
            eprintln!("could not drop {}: {error}", self.name);
        }
    }
}
