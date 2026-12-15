//! 0.2.0 table browser UX and refresh shortcut tests (`F6`):
//! - `Ctrl+R` / `Cmd+R` active-tab refresh (SQL table browser & Redis key view)
//! - No orange focus ring around the whole `DataTable` after arrow keys or `Delete`
//! - Cell actions preserved alongside `Cut / Copy / Paste / Select All` in edit mode

use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, SharedString, TestAppContext,
    component::ActiveTheme as _, test::TestWindowExt as _,
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, RedisConfig, Secret},
    redis::{RedisDriver, RedisKey},
};

use crate::common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell, cell_id, label, live, settle};

#[cfg(target_os = "macos")]
const REFRESH_KEY: &str = "cmd-r";
#[cfg(not(target_os = "macos"))]
const REFRESH_KEY: &str = "ctrl-r";

fn step(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    act: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn has(window: &mut gpui_kit::Window, row: usize, col: usize, id: &'static str) -> bool {
    window.within(cell_id(row, col)).try_find(id).is_some()
}

fn menu_click(cx: &mut TestAppContext, window: AnyWindowHandle, item_label: &str) {
    step(cx, window, |window, cx| {
        let item = window.within("popup-menu").find_by_label(item_label);
        let id = item.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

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

fn dev_redis_driver(database: u32) -> Arc<RedisDriver> {
    let config = dev_redis_config(database);
    let password = Secret::new("krust-dev");
    let driver = common::block(async move { RedisDriver::connect(&config, Some(&password)).await })
        .expect("connect to dev Redis");
    Arc::new(driver)
}

struct RedisKeyGuard {
    entries: Vec<(u16, RedisKey)>,
}

impl RedisKeyGuard {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn track(&mut self, db: u16, key: impl Into<RedisKey>) -> RedisKey {
        let key = key.into();
        self.entries.push((db, key.clone()));
        key
    }
}

impl Drop for RedisKeyGuard {
    fn drop(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut self.entries);
        common::block(async move {
            let config = dev_redis_config(0);
            let password = Secret::new("krust-dev");
            let Ok(driver) = RedisDriver::connect(&config, Some(&password)).await else {
                return;
            };
            for (db, key) in entries {
                if driver.current_db() != db && driver.select_db(db).await.is_err() {
                    continue;
                }
                let _ = driver.delete_key(&key).await;
            }
        });
    }
}

fn open_redis_connection(
    cx: &mut TestAppContext,
    dir: &Path,
    database: u32,
) -> (Fixture, AnyWindowHandle) {
    let fixture = common::open(cx, dir);
    let window = fixture.window;
    let id = ConnectionId::new("c-f6-redis");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "f6-redis".into(),
                    color: ColorPreset::Red,
                    icon: "layers".into(),
                    production: false,
                    config: ConnectionConfig::Redis(dev_redis_config(database)),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("rail:c-f6-redis", cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-pattern").is_some()
    });
    (fixture, window)
}

#[gpui_kit::test]
fn ctrl_r_refreshes_active_sql_table_tab(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create_in(
        Store::Postgres,
        "f6_refresh",
        "id INT PRIMARY KEY, note VARCHAR(32)",
        "INSERT INTO {table} (id, note) VALUES (1, 'first')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 2).as_deref() == Some("first")
    });

    step(cx, window, |window, cx| {
        window.click(cell_id(0, 1), cx);
    });
    scratch.run("INSERT INTO {table} (id, note) VALUES (2, 'second')");
    step(cx, window, |window, cx| {
        window.press(REFRESH_KEY, cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 1, 2).as_deref() == Some("second")
    });
}

#[gpui_kit::test]
fn ctrl_r_refreshes_active_redis_key_tab(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let driver = dev_redis_driver(11);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key_name = format!("f6_refresh_{}_{nanos}", std::process::id());
    let mut guard = RedisKeyGuard::new();
    let key = guard.track(11, key_name.clone());
    {
        let driver = driver.clone();
        let key = key.clone();
        common::block(async move { driver.set_string(&key, "before", false).await.unwrap() });
    }

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), 11);
    let item_id = ElementId::from(SharedString::from(format!("redis-key:{key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(item_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(item_id.clone(), cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-string-value") == "before"
    });

    {
        let driver = driver.clone();
        let key = key.clone();
        common::block(async move { driver.set_string(&key, "after", false).await.unwrap() });
    }
    step(cx, window, |window, cx| {
        window.press(REFRESH_KEY, cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-string-value") == "after"
    });
}

#[gpui_kit::test]
fn arrow_keys_and_delete_do_not_draw_orange_focus_ring_around_table(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create_in(
        Store::Postgres,
        "f6_ring",
        "id INT PRIMARY KEY, name VARCHAR(32)",
        "INSERT INTO {table} (id, name) VALUES (1, 'alpha')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 1).as_deref() == Some("1")
    });

    step(cx, window, |window, cx| {
        window.click(cell_id(0, 1), cx);
    });
    step(cx, window, |window, cx| {
        window.press("right", cx);
    });
    step(cx, window, |window, cx| {
        window.press("delete", cx);
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            has(window, 0, 0, "deleted"),
            "Delete should still mark the active row for deletion"
        );
        let table_bounds = window.find("table").bounds();
        let scale = window.scale_factor();
        let min_width = (f32::from(table_bounds.size.width) - 2.0) * scale;
        let min_height = (f32::from(table_bounds.size.height) - 2.0) * scale;
        let ring = cx.theme().ring;

        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        let has_ring_around_table = quads.iter().any(|quad| {
            let color = quad.border_color;
            let same_hue = color.a > 0.0
                && (color.h - ring.h).abs() < 0.02
                && (color.s - ring.s).abs() < 0.02
                && (color.l - ring.l).abs() < 0.02;
            let has_border = quad.border_widths.top.as_f32() > 0.0
                || quad.border_widths.left.as_f32() > 0.0
                || quad.border_widths.right.as_f32() > 0.0
                || quad.border_widths.bottom.as_f32() > 0.0;
            let covers_table = quad.bounds.size.width.as_f32() >= min_width
                && quad.bounds.size.height.as_f32() >= min_height;
            same_hue && has_border && covers_table
        });
        assert!(
            !has_ring_around_table,
            "DataTable should not paint an orange focus ring around the whole table"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn cell_editor_context_menu_keeps_text_and_cell_actions(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create_in(
        Store::Postgres,
        "f6_menu",
        "id INT PRIMARY KEY, note VARCHAR(32)",
        "INSERT INTO {table} (id, note) VALUES (1, 'hello')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 2).as_deref() == Some("hello")
    });

    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("cell-editor").is_some());
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.right_click("cell-editor", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("popup-menu").is_some(),
            "right-clicking inside cell-editor opens PopupMenu"
        );
        assert!(
            window.try_find("cell-editor").is_some(),
            "cell-editor must remain open while context menu is open"
        );
        let menu = window.within("popup-menu");
        for expected in [
            "Cut",
            "Copy",
            "Paste",
            "Select All",
            "Set NULL",
            "Revert cell",
            "Add row",
            "Delete row",
        ] {
            assert!(
                menu.try_find_by_label(expected).is_some(),
                "edit-mode context menu missing {expected}"
            );
        }
        assert!(
            menu.try_find_by_label("Edit cell").is_none(),
            "Edit cell should not appear while already editing"
        );
    })
    .unwrap();

    menu_click(cx, window, "Copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("hello".to_owned()),
        "Copy from edit-mode context menu should copy editor selection"
    );
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("cell-editor").is_some(),
            "cell-editor stays open after Copy"
        );
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.right_click("cell-editor", cx);
    });
    menu_click(cx, window, "Set NULL");
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("cell-editor").is_none(),
            "Set NULL closes cell-editor"
        );
        assert!(has(window, 0, 2, "null"));
        assert_eq!(label(window, "pending-count"), "1 change");
    })
    .unwrap();
}
