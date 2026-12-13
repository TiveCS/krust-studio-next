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
    Window, test::TestWindowExt as _,
};
use krust_core::{
    connections::{ConnectionStore, MemorySecrets, PasswordChange},
    model::{
        Cell, ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, SqlConfig, TlsMode,
    },
    sql::{Outcome, SqlDriver as _, postgres::PgDriver},
};

pub struct Fixture {
    pub window: AnyWindowHandle,
    pub shell: Entity<app::shell::Shell>,
    pub state: app::AppState,
    pub secrets: Arc<MemorySecrets>,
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
    let state = cx.update(|cx| app::AppState::new(store, cx));
    let opening = cx.update({
        let state = state.clone();
        |cx| app::open_main_window(state, cx)
    });
    cx.run_until_parked();
    let (window, shell) = finished(opening).expect("the main window opens");
    Fixture {
        window,
        shell,
        state,
        secrets,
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

/// Opens the main window with a connection to the dev Postgres, connects,
/// and opens `table` from the object tree.
pub fn open_table(cx: &mut TestAppContext, dir: &Path, table: &str) -> AnyWindowHandle {
    open_table_on(cx, dir, table, false)
}

/// [`open_table`] on a connection that is Production or not.
pub fn open_table_on(
    cx: &mut TestAppContext,
    dir: &Path,
    table: &str,
    production: bool,
) -> AnyWindowHandle {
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
                    config: ConnectionConfig::Postgres(dev_postgres()),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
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
    let item = ElementId::from(SharedString::from(format!("table:public.{table}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(item.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| window.click(item, cx))
        .unwrap();
    // A cell has a label once its page has loaded.
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 1).is_some()
    });
    window
}

pub fn dev_postgres() -> SqlConfig {
    SqlConfig {
        host: "127.0.0.1".into(),
        port: 15432,
        user: "krust".into(),
        database: Some("krust".into()),
        tls: TlsMode::Prefer,
        ssh: None,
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

/// A table that a test creates on the dev Postgres and drops when it ends,
/// so the seed tables stay as seeded. Queries go through a connection of
/// their own, not through the app.
pub struct Scratch {
    pub name: String,
    driver: Arc<PgDriver>,
}

impl Scratch {
    /// Creates `public.<prefix>_<unique>` with `columns`, then runs `setup`,
    /// where `{table}` stands for the quoted table name.
    pub fn create(prefix: &str, columns: &str, setup: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let name = format!("{prefix}_{}_{unique}", std::process::id());
        let driver = Arc::new(
            block(async {
                PgDriver::connect(&dev_postgres(), Some(&Secret::new("krust-dev"))).await
            })
            .expect("connect to the dev Postgres"),
        );
        let scratch = Self { name, driver };
        scratch.run(&format!("CREATE TABLE {{table}} ({columns})"));
        if !setup.is_empty() {
            scratch.run(setup);
        }
        scratch
    }

    fn quoted(&self) -> String {
        format!("public.\"{}\"", self.name)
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
