//! Quick-open palette window tests against the dev Postgres, MariaDB, and
//! Redis instances in `dev/compose.yaml` (0.1.0 feedback, F4c).

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AppContext as _, ElementId, Role, SharedString, TestAppContext,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use krust_core::{
    connections::PasswordChange,
    model::{
        ColorPreset, Connection, ConnectionConfig, ConnectionId, RedisConfig, Secret, SqlConfig,
    },
    redis::{RedisDriver, RedisKey},
    sql::{SqlDriver, mariadb::MariaDbDriver},
};

use crate::common;

const WAIT: Duration = Duration::from_secs(2);
const ROOT_PASSWORD: &str = "krust-dev-root";
const REDIS_DB: u16 = 10;

#[cfg(target_os = "macos")]
const CTRL_P: &str = "cmd-p";
#[cfg(not(target_os = "macos"))]
const CTRL_P: &str = "ctrl-p";

#[cfg(target_os = "macos")]
const CTRL_K: &str = "cmd-k";
#[cfg(not(target_os = "macos"))]
const CTRL_K: &str = "ctrl-k";

fn dev_redis_config(database: u32) -> RedisConfig {
    RedisConfig {
        host: "127.0.0.1".into(),
        port: 16379,
        username: None,
        database,
        tls: false,
        ssh: None,
    }
}

fn root_mariadb_config(
    database: Option<&str>,
    shown_schemas: Option<BTreeSet<String>>,
) -> SqlConfig {
    SqlConfig {
        port: 13306,
        user: "root".into(),
        database: database.map(str::to_owned),
        shown_schemas,
        ..common::dev_postgres()
    }
}

struct ScratchRedisKey {
    db: u16,
    key: RedisKey,
}

impl ScratchRedisKey {
    fn create(suffix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let key = RedisKey::from(format!("f4c_{}_{nanos}:{suffix}", std::process::id()));
        let config = dev_redis_config(u32::from(REDIS_DB));
        let key_write = key.clone();
        common::block(async move {
            let driver = RedisDriver::connect(&config, Some(&Secret::new("krust-dev")))
                .await
                .expect("connect to dev Redis");
            driver
                .set_string(&key_write, "palette-check", false)
                .await
                .expect("seed scratch Redis key");
        });
        Self { db: REDIS_DB, key }
    }
}

impl Drop for ScratchRedisKey {
    fn drop(&mut self) {
        let db = self.db;
        let key = self.key.clone();
        common::block(async move {
            let config = dev_redis_config(u32::from(db));
            if let Ok(driver) = RedisDriver::connect(&config, Some(&Secret::new("krust-dev"))).await
            {
                let _ = driver.delete_key(&key).await;
            }
        });
    }
}

struct ScratchMariaDb {
    name: String,
    driver: Arc<dyn SqlDriver>,
}

impl ScratchMariaDb {
    fn create(prefix: &str, table: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let name = format!("f4c_{prefix}_{}_{nanos}", std::process::id());
        let config = root_mariadb_config(None, None);
        let driver = common::block(async move {
            let driver = MariaDbDriver::connect(&config, Some(&Secret::new(ROOT_PASSWORD))).await?;
            Ok::<_, krust_core::sql::SqlError>(Arc::new(driver) as Arc<dyn SqlDriver>)
        })
        .expect("connect to dev MariaDB as root");
        let scratch = Self { name, driver };
        let quoted_db = scratch.driver.dialect().quote_ident(&scratch.name);
        scratch.run(&format!("CREATE DATABASE {quoted_db}"));
        scratch.create_table(table);
        scratch
    }

    fn create_table(&self, table: &str) {
        let quoted_db = self.driver.dialect().quote_ident(&self.name);
        let quoted_table = self.driver.dialect().quote_ident(table);
        self.run(&format!(
            "CREATE TABLE {quoted_db}.{quoted_table} (id INT PRIMARY KEY)"
        ));
    }

    fn run(&self, sql: &str) {
        let driver = self.driver.clone();
        let sql = sql.to_owned();
        common::block(async move { driver.execute(&sql).await }).expect("the statement runs");
    }
}

impl Drop for ScratchMariaDb {
    fn drop(&mut self) {
        let quoted = self.driver.dialect().quote_ident(&self.name);
        let sql = format!("DROP DATABASE IF EXISTS {quoted}");
        let driver = self.driver.clone();
        if let Err(error) = common::block(async move { driver.execute(&sql).await }) {
            eprintln!("could not drop {}: {error}", self.name);
        }
    }
}

fn selected_option_label(window: &gpui_kit::Window) -> Option<String> {
    window
        .find_all_by_role(Role::ListBoxOption)
        .into_iter()
        .find(|row| row.selected() == Some(true))
        .and_then(|row| row.label().map(str::to_owned))
}

#[gpui_kit::test]
async fn ctrl_p_and_ctrl_k_filter_open_tabs_across_connections_and_escape_closes(
    cx: &mut TestAppContext,
) {
    if !common::live() {
        return;
    }

    let redis_key = ScratchRedisKey::create("session_token");
    let redis_key_name = redis_key.key.display().into_owned();
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    let pg_id = ConnectionId::new("c-pg");
    let redis_id = ConnectionId::new("c-redis");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections
                .save(
                    Connection {
                        id: pg_id.clone(),
                        name: "Dev Postgres".into(),
                        color: ColorPreset::Blue,
                        icon: "database".into(),
                        production: false,
                        config: common::Store::Postgres.config(),
                    },
                    PasswordChange::Set(Secret::new("krust-dev")),
                    PasswordChange::Keep,
                    cx,
                )
                .unwrap();
            connections
                .save(
                    Connection {
                        id: redis_id.clone(),
                        name: "Dev Redis".into(),
                        color: ColorPreset::Red,
                        icon: "layers".into(),
                        production: false,
                        config: ConnectionConfig::Redis(dev_redis_config(u32::from(REDIS_DB))),
                    },
                    PasswordChange::Set(Secret::new("krust-dev")),
                    PasswordChange::Keep,
                    cx,
                )
                .unwrap();
        });
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-pg", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("table:public.big_table").is_some()
            && window.try_find("table:public.type_matrix").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.click("rail:c-redis", cx);
    })
    .unwrap();
    let redis_prefix = redis_key_name.split(':').next().unwrap().to_owned();
    let redis_folder_id =
        ElementId::from(SharedString::from(format!("redis-folder:{redis_prefix}")));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(redis_folder_id.clone()).is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.click("rail:c-pg", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("table:public.big_table").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_P, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_some() && window.try_find("quick-open-input").is_some()
    });

    let type_matrix_row = ElementId::from("quick-open-row:table:c-pg:public.type_matrix");
    let big_table_row = ElementId::from("quick-open-row:table:c-pg:public.big_table");
    let redis_row = ElementId::from(SharedString::from(format!(
        "quick-open-row:redis:c-redis:db{REDIS_DB}:{redis_key_name}"
    )));

    cx.update_window(window, |_, window, cx| {
        window.input("matr", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(type_matrix_row.clone()).is_some()
            && window.try_find(big_table_row.clone()).is_none()
    });

    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none()
            && window.try_find("tab:public.type_matrix").is_some()
    });
    let crumbs = cx.update(|cx| fixture.shell.read(cx).breadcrumb(cx));
    assert_eq!(crumbs, vec!["Dev Postgres", "krust", "public.type_matrix"]);

    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_K, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_some()
    });

    let first_selected = cx
        .update_window(window, |_, window, cx| {
            let initial = selected_option_label(window);
            window.press("down", cx);
            initial
        })
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        let next = selected_option_label(window);
        next.is_some() && next != first_selected
    });
    cx.update_window(window, |_, window, cx| {
        window.press("up", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        selected_option_label(window) == first_selected
    });

    cx.update_window(window, |_, window, cx| {
        window.input("bt", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(big_table_row.clone()).is_some()
            && window.try_find(type_matrix_row.clone()).is_none()
    });
    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none() && window.try_find("tab:public.big_table").is_some()
    });
    let crumbs = cx.update(|cx| fixture.shell.read(cx).breadcrumb(cx));
    assert_eq!(crumbs, vec!["Dev Postgres", "krust", "public.big_table"]);

    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_P, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.input("session_token", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(redis_row.clone()).is_some()
            && window.try_find(big_table_row.clone()).is_none()
    });
    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            common::label(window, redis_row.clone()),
            format!("{redis_key_name} · Dev Redis · DB {REDIS_DB}")
        );
        window.press("enter", cx);
    })
    .unwrap();
    let redis_tab_id = ElementId::from(SharedString::from(format!(
        "tab:db{REDIS_DB}:{redis_key_name}"
    )));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none() && window.try_find(redis_tab_id.clone()).is_some()
    });
    let crumbs = cx.update(|cx| fixture.shell.read(cx).breadcrumb(cx));
    assert_eq!(
        crumbs,
        vec!["Dev Redis", &format!("db{REDIS_DB}:{redis_key_name}")]
    );

    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_K, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.input("big", cx);
        window.press("escape", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none() && window.try_find("quick-open").is_none()
    });
}

#[gpui_kit::test]
async fn hidden_databases_stay_out_of_quick_open(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }

    let scratch = ScratchMariaDb::create("vis", "visible_orders");
    let visible_db = scratch.name.clone();
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    let id = ConnectionId::new("c-maria-filtered");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections
                .save(
                    Connection {
                        id: id.clone(),
                        name: "Filtered MariaDB".into(),
                        color: ColorPreset::Teal,
                        icon: "database".into(),
                        production: false,
                        config: ConnectionConfig::MariaDb(root_mariadb_config(
                            Some("krust"),
                            Some(BTreeSet::from([visible_db.clone()])),
                        )),
                    },
                    PasswordChange::Set(Secret::new(ROOT_PASSWORD)),
                    PasswordChange::Keep,
                    cx,
                )
                .unwrap();
        });
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-maria-filtered", cx);
    })
    .unwrap();
    let visible_schema_id = ElementId::from(SharedString::from(format!("schema:{visible_db}")));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(visible_schema_id.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.click(visible_schema_id, cx);
    })
    .unwrap();
    let visible_table_tree = ElementId::from(SharedString::from(format!(
        "table:{visible_db}.visible_orders"
    )));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(visible_table_tree.clone()).is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_P, cx);
    })
    .unwrap();
    let visible_row = ElementId::from(SharedString::from(format!(
        "quick-open-row:table:c-maria-filtered:{visible_db}.visible_orders"
    )));
    let hidden_big = ElementId::from("quick-open-row:table:c-maria-filtered:krust.big_table");
    let hidden_matrix = ElementId::from("quick-open-row:table:c-maria-filtered:krust.type_matrix");
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_some() && window.try_find(visible_row.clone()).is_some()
    });

    cx.update_window(window, |_, window, cx| {
        assert!(
            window.try_find(hidden_big.clone()).is_none(),
            "big_table from hidden database krust must stay out"
        );
        assert!(
            window.try_find(hidden_matrix.clone()).is_none(),
            "type_matrix from hidden database krust must stay out"
        );
        window.input("big_table", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open-empty").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });

    cx.update_window(window, |_, window, cx| {
        window.click("tree-show-all", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("schema:krust").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_P, cx);
        window.input("big_table", cx);
    })
    .unwrap();
    // The list draws 10 rows. With every database shown, the databases of
    // tests that run at the same time can fill them, so search for each table.
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(hidden_big.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.press("ctrl-a", cx);
        window.input("visible_orders", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(visible_row.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });
}

#[gpui_kit::test]
async fn closed_shown_database_loads_on_open_without_expanding_tree(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }

    let open_scratch = ScratchMariaDb::create("open", "open_items");
    let closed_scratch = ScratchMariaDb::create("closed", "closed_invoices");
    let hidden_scratch = ScratchMariaDb::create("hidden", "hidden_secrets");
    let open_db = open_scratch.name.clone();
    let closed_db = closed_scratch.name.clone();
    let hidden_db = hidden_scratch.name.clone();

    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    let id = ConnectionId::new("c-maria-closed");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections
                .save(
                    Connection {
                        id: id.clone(),
                        name: "Multi MariaDB".into(),
                        color: ColorPreset::Teal,
                        icon: "database".into(),
                        production: false,
                        config: ConnectionConfig::MariaDb(root_mariadb_config(
                            Some(&open_db),
                            Some(BTreeSet::from([open_db.clone(), closed_db.clone()])),
                        )),
                    },
                    PasswordChange::Set(Secret::new(ROOT_PASSWORD)),
                    PasswordChange::Keep,
                    cx,
                )
                .unwrap();
        });
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-maria-closed", cx);
    })
    .unwrap();
    let open_table_tree =
        ElementId::from(SharedString::from(format!("table:{open_db}.open_items")));
    let closed_schema_id = ElementId::from(SharedString::from(format!("schema:{closed_db}")));
    let hidden_schema_id = ElementId::from(SharedString::from(format!("schema:{hidden_db}")));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(open_table_tree.clone()).is_some()
            && window.try_find(closed_schema_id.clone()).is_some()
    });

    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            window.find(closed_schema_id.clone()).expanded(),
            Some(false)
        );
        assert!(window.try_find(hidden_schema_id.clone()).is_none());
        window.press(CTRL_P, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open-input").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.input("closed_inv", cx);
    })
    .unwrap();

    let closed_row = ElementId::from(SharedString::from(format!(
        "quick-open-row:table:c-maria-closed:{closed_db}.closed_invoices"
    )));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(closed_row.clone()).is_some()
            && window.try_find("quick-open-loading").is_none()
    });

    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            window.find(closed_row.clone()).selected(),
            Some(true),
            "closed database match becomes selected when it loads"
        );
        window.press("enter", cx);
    })
    .unwrap();

    let closed_tab = ElementId::from(SharedString::from(format!(
        "tab:{closed_db}.closed_invoices"
    )));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none() && window.try_find(closed_tab.clone()).is_some()
    });
    let crumbs = cx.update(|cx| fixture.shell.read(cx).breadcrumb(cx));
    assert_eq!(
        crumbs,
        vec![
            "Multi MariaDB",
            open_db.as_str(),
            &format!("{closed_db}.closed_invoices"),
        ]
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find(closed_schema_id.clone()).expanded(),
            Some(false),
            "loading closed database for quick open must not expand it in the sidebar"
        );
    })
    .unwrap();

    closed_scratch.create_table("after_cache");
    cx.update_window(window, |_, window, cx| {
        window.click(closed_schema_id.clone(), cx);
    })
    .unwrap();
    let closed_table_tree = ElementId::from(SharedString::from(format!(
        "table:{closed_db}.closed_invoices"
    )));
    let after_cache_tree =
        ElementId::from(SharedString::from(format!("table:{closed_db}.after_cache")));
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(closed_table_tree.clone()).is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find(after_cache_tree.clone()).is_none(),
            "expanding the closed database must reuse the cached tables from quick open"
        );
    })
    .unwrap();

    hidden_scratch.create_table("late_hidden");
    cx.update_window(window, |_, window, cx| {
        window.click("tree-show-all", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find(hidden_schema_id.clone()).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.click(hidden_schema_id, cx);
    })
    .unwrap();
    let late_hidden_tree =
        ElementId::from(SharedString::from(format!("table:{hidden_db}.late_hidden")));
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(late_hidden_tree.clone()).is_some()
    });
}

#[gpui_kit::test]
fn quick_open_searches_column_names_and_focuses_the_column(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let pg_id = ConnectionId::new("c-pg-cols");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections
                .save(
                    Connection {
                        id: pg_id.clone(),
                        name: "Dev Postgres".into(),
                        color: ColorPreset::Teal,
                        icon: "database".into(),
                        production: false,
                        config: ConnectionConfig::Postgres(common::dev_postgres()),
                    },
                    PasswordChange::Set(Secret::new("krust-dev")),
                    PasswordChange::Keep,
                    cx,
                )
                .unwrap();
        });
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(format!("rail:{}", pg_id.as_str()), cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("table:public.type_matrix").is_some()
    });

    // Open Quick Open; empty query must NOT list column rows.
    cx.update_window(window, |_, window, cx| {
        window.press(CTRL_P, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window
                .try_find("quick-open-row:column:c-pg-cols:public.type_matrix:c_jsonb")
                .is_none(),
            "empty Quick Open must not flood with column rows"
        );
    })
    .unwrap();

    // Typing a column name finds the column and names its table in aria_label.
    cx.update_window(window, |_, window, cx| {
        window.input("c_jsonb", cx);
    })
    .unwrap();
    let column_row = "quick-open-row:column:c-pg-cols:public.type_matrix:c_jsonb";
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find(column_row).is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find(column_row).label(),
            Some("c_jsonb · Dev Postgres · public.type_matrix")
        );
    })
    .unwrap();

    // Pressing Enter opens `type_matrix` and selects the `c_jsonb` column.
    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, cx| {
        window.try_find("quick-open").is_none()
            && fixture
                .shell
                .read(cx)
                .active_table_browser()
                .and_then(|browser| browser.read(cx).selected_column_name(cx))
                .as_deref()
                == Some("c_jsonb")
    });
}
