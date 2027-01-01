//! Redis browser window tests against the dev Redis in `dev/compose.yaml`,
//! driven through the real GPUI views with pointer and keyboard input.
//!
//! Live tests run when `KRUST_LIVE=1` and clean up every scratch key on drop.

use std::{
    path::Path,
    process::Command,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, ScrollDelta, SharedString, TestAppContext, point,
    px, test::TestWindowExt as _,
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, RedisConfig, Secret},
    redis::{KeyType, RedisDriver, RedisKey, RedisValue, StreamEntry, Ttl},
};

use crate::{
    common::{Fixture, LIVE_WAIT, block, label, live, open, settle},
    panes::menu,
    together::leave_before_the_answer,
    windows::popped_one,
};

pub(crate) fn dev_redis_config(database: u32) -> RedisConfig {
    RedisConfig {
        host: "127.0.0.1".into(),
        port: 16379,
        username: None,
        database,
        tls: false,
        ssh: None,
    }
}

pub(crate) fn dev_redis_driver(database: u32) -> Arc<RedisDriver> {
    let config = dev_redis_config(database);
    let password = Secret::new("krust-dev");
    let driver = block(async move { RedisDriver::connect(&config, Some(&password)).await })
        .expect("connect to dev Redis");
    Arc::new(driver)
}

pub(crate) fn unique_prefix(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("p8w_{tag}_{}_{nanos}:", std::process::id())
}

/// Deletes every registered `(db, key)` on drop, even if a test panics.
pub(crate) struct RedisKeyGuard {
    entries: Vec<(u16, RedisKey)>,
}

impl RedisKeyGuard {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(crate) fn track(&mut self, db: u16, key: impl Into<RedisKey>) -> RedisKey {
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
        block(async move {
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

/// Runs `redis-cli` inside the dev Redis container when `podman` or `docker`
/// is available on `PATH` and can reach `krust-dev-redis-1`.
fn redis_cli(args: &[&str]) -> Option<String> {
    for runtime in ["podman", "docker"] {
        let Ok(output) = Command::new(runtime)
            .args([
                "exec",
                "krust-dev-redis-1",
                "redis-cli",
                "-a",
                "krust-dev",
                "--no-auth-warning",
            ])
            .args(args)
            .output()
        else {
            continue;
        };
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            return Some(text);
        }
    }
    None
}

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

fn fill_input(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId> + Clone,
    text: &str,
) {
    step(cx, window, |window, cx| {
        window.click(id.clone(), cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(text, cx);
    });
}

pub(crate) fn open_redis_connection(
    cx: &mut TestAppContext,
    dir: &Path,
    production: bool,
) -> (Fixture, AnyWindowHandle) {
    let fixture = open(cx, dir);
    let window = fixture.window;
    let id = ConnectionId::new("c-local-redis");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "local-redis".into(),
                    color: ColorPreset::Red,
                    icon: "layers".into(),
                    production,
                    config: ConnectionConfig::Redis(dev_redis_config(0)),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("rail:c-local-redis", cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-pattern").is_some()
            && window.try_find("redis-db-select").is_some()
            && window.try_find("redis-console").is_some()
            && window.try_find("redis-new-key").is_some()
    });
    (fixture, window)
}

#[gpui_kit::test]
fn non_live_shell_hides_redis_controls_until_connected(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path());
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new("c-offline-redis"),
                    name: "offline-redis".into(),
                    color: ColorPreset::Red,
                    icon: "layers".into(),
                    production: false,
                    config: ConnectionConfig::Redis(dev_redis_config(0)),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("redis-new-key").is_none());
        assert!(window.try_find("redis-console").is_none());
        assert!(window.try_find("welcome-redis-console").is_none());
        assert!(window.try_find("redis-pattern").is_none());
        assert!(window.try_find("redis-db-select").is_none());
    })
    .unwrap();
}

/// Definition of done step 6: find keys by pattern, edit string, hash, list,
/// set, sorted set, stream, and TTL, run console commands, and delete in place.
#[gpui_kit::test]
fn dod_step_6_pattern_search_all_types_ttl_console_and_delete(cx: &mut TestAppContext) {
    if !live() {
        return;
    }

    let verifier = dev_redis_driver(0);
    let prefix = unique_prefix("dod6");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();

    let str_key = guard.track(0, format!("{prefix}str"));
    let hash_key = guard.track(0, format!("{prefix}hash"));
    let list_key = guard.track(0, format!("{prefix}list"));
    let set_key = guard.track(0, format!("{prefix}set"));
    let zset_key = guard.track(0, format!("{prefix}zset"));
    let stream_key = guard.track(0, format!("{prefix}stream"));

    // Seed all 6 core types outside the app.
    let initial_stream_id = {
        let v = verifier.clone();
        let (sk, hk, lk, setk, zk, stk) = (
            str_key.clone(),
            hash_key.clone(),
            list_key.clone(),
            set_key.clone(),
            zset_key.clone(),
            stream_key.clone(),
        );
        block(async move {
            v.set_string(&sk, "initial value", false).await.unwrap();
            v.hash_set(&hk, "f1", "v1").await.unwrap();
            v.hash_set(&hk, "f2", "v2").await.unwrap();
            v.list_push(&lk, "first", false).await.unwrap();
            v.list_push(&lk, "second", false).await.unwrap();
            v.list_push(&lk, "third", false).await.unwrap();
            v.set_add(&setk, "alpha").await.unwrap();
            v.set_add(&setk, "beta").await.unwrap();
            v.zset_add(&zk, "alice", 10.0).await.unwrap();
            v.zset_add(&zk, "bob", 20.0).await.unwrap();
            v.stream_add(&stk, "*", &[("event".into(), "boot".into())])
                .await
                .unwrap()
        })
    };

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), false);

    // Pattern search via SCAN MATCH.
    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });
    let folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder_id.clone(), cx));

    let key_id = |k: &RedisKey| ElementId::from(SharedString::from(format!("redis-key:{k}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        [
            &str_key,
            &hash_key,
            &list_key,
            &set_key,
            &zset_key,
            &stream_key,
        ]
        .iter()
        .all(|k| window.try_find(key_id(k)).is_some())
    });

    // 1. String + TTL.
    step(cx, window, |window, cx| window.click(key_id(&str_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "String"
            && label(window, "redis-ttl-display") == "No expiry"
    });
    fill_input(cx, window, "redis-string-value", "edited string");
    step(cx, window, |window, cx| {
        window.click("redis-string-save", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-status") == "Saved value"
    });
    {
        let v = verifier.clone();
        let k = str_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(details.kind, KeyType::String);
        assert_eq!(details.value, RedisValue::String("edited string".into()));
    }
    if let Some(cli) = redis_cli(&["GET", str_key.as_text().unwrap()]) {
        assert_eq!(cli, "edited string");
    }

    // TTL: set 120s then remove expiry.
    fill_input(cx, window, "redis-ttl-input", "120");
    step(cx, window, |window, cx| window.click("redis-ttl-save", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-ttl-display").ends_with(" s")
    });
    {
        let v = verifier.clone();
        let k = str_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert!(
            matches!(details.ttl, Ttl::Seconds(secs) if secs > 0 && secs <= 120),
            "expected positive TTL, got {:?}",
            details.ttl
        );
    }
    if let Some(cli) = redis_cli(&["TTL", str_key.as_text().unwrap()]) {
        let secs: i64 = cli.parse().expect("numeric TTL from redis-cli");
        assert!(secs > 0 && secs <= 120, "unexpected redis-cli TTL: {secs}");
    }

    step(cx, window, |window, cx| window.click("redis-ttl-clear", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-ttl-display") == "No expiry"
    });
    {
        let v = verifier.clone();
        let k = str_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(details.ttl, Ttl::NoExpiry);
    }
    if let Some(cli) = redis_cli(&["TTL", str_key.as_text().unwrap()]) {
        assert_eq!(cli, "-1");
    }

    // 2. Hash: add field + remove field.
    step(cx, window, |window, cx| window.click(key_id(&hash_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "Hash"
            && window.try_find("redis-hash-remove:f1").is_some()
    });
    fill_input(cx, window, "redis-hash-new-field", "role");
    fill_input(cx, window, "redis-hash-new-value", "admin");
    step(cx, window, |window, cx| window.click("redis-hash-add", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-hash-remove:role").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-hash-remove:f1", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-hash-remove:f1").is_none()
    });
    {
        let v = verifier.clone();
        let k = hash_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(
            details.value,
            RedisValue::Hash(vec![
                ("f2".into(), "v2".into()),
                ("role".into(), "admin".into()),
            ])
        );
    }
    if let Some(cli) = redis_cli(&["HGET", hash_key.as_text().unwrap(), "role"]) {
        assert_eq!(cli, "admin");
    }

    // 3. List: add item + edit item + remove item.
    step(cx, window, |window, cx| window.click(key_id(&list_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "List" && window.try_find("redis-list-edit:1").is_some()
    });
    fill_input(cx, window, "redis-list-new-value", "fourth");
    step(cx, window, |window, cx| {
        window.click("redis-list-push-tail", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-list-edit:3").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-list-edit:1", cx)
    });
    fill_input(cx, window, "redis-list-edit-input", "second-edited");
    step(cx, window, |window, cx| {
        window.click("redis-list-save:1", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-status") == "Saved item"
    });
    step(cx, window, |window, cx| {
        window.click("redis-list-remove:0", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-list-edit:3").is_none()
    });
    {
        let v = verifier.clone();
        let k = list_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(
            details.value,
            RedisValue::List(vec![
                "second-edited".into(),
                "third".into(),
                "fourth".into(),
            ])
        );
    }
    if let Some(cli) = redis_cli(&["LRANGE", list_key.as_text().unwrap(), "0", "-1"]) {
        assert_eq!(cli, "second-edited\nthird\nfourth");
    }

    // 4. Set: add member + remove member.
    step(cx, window, |window, cx| window.click(key_id(&set_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "Set"
            && window.try_find("redis-set-remove:alpha").is_some()
    });
    fill_input(cx, window, "redis-set-new-member", "gamma");
    step(cx, window, |window, cx| window.click("redis-set-add", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-set-remove:gamma").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-set-remove:alpha", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-set-remove:alpha").is_none()
    });
    {
        let v = verifier.clone();
        let k = set_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(
            details.value,
            RedisValue::Set(vec!["beta".into(), "gamma".into()])
        );
    }
    if let Some(cli) = redis_cli(&["SISMEMBER", set_key.as_text().unwrap(), "gamma"]) {
        assert_eq!(cli, "1");
    }

    // 5. Sorted set: add member + update score + remove member.
    step(cx, window, |window, cx| window.click(key_id(&zset_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "Sorted set"
            && window.try_find("redis-zset-remove:bob").is_some()
    });
    fill_input(cx, window, "redis-zset-new-member", "charlie");
    fill_input(cx, window, "redis-zset-new-score", "15.5");
    step(cx, window, |window, cx| window.click("redis-zset-add", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-zset-remove:charlie").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-zset-edit:alice", cx)
    });
    fill_input(cx, window, "redis-zset-edit-score", "42.5");
    step(cx, window, |window, cx| {
        window.click("redis-zset-save:alice", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-status") == "Updated score"
    });
    step(cx, window, |window, cx| {
        window.click("redis-zset-remove:bob", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-zset-remove:bob").is_none()
    });
    {
        let v = verifier.clone();
        let k = zset_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(
            details.value,
            RedisValue::ZSet(vec![("charlie".into(), 15.5), ("alice".into(), 42.5)])
        );
    }
    if let Some(cli) = redis_cli(&["ZSCORE", zset_key.as_text().unwrap(), "alice"]) {
        assert_eq!(cli, "42.5");
    }

    // 6. Stream: add entry + remove entry.
    step(cx, window, |window, cx| {
        window.click(key_id(&stream_key), cx)
    });
    let initial_remove_id = ElementId::from(SharedString::from(format!(
        "redis-stream-remove:{initial_stream_id}"
    )));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "Stream"
            && window.try_find(initial_remove_id.clone()).is_some()
    });
    fill_input(cx, window, "redis-stream-new-field", "event");
    fill_input(cx, window, "redis-stream-new-value", "edited");
    step(cx, window, |window, cx| {
        window.click("redis-stream-add", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-status").starts_with("Added entry")
    });
    step(cx, window, |window, cx| {
        window.click(initial_remove_id.clone(), cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(initial_remove_id.clone()).is_none()
    });
    {
        let v = verifier.clone();
        let k = stream_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(details.total_len, 1);
        let RedisValue::Stream(entries) = details.value else {
            panic!("expected stream value");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0],
            StreamEntry {
                id: entries[0].id.clone(),
                fields: vec![("event".into(), "edited".into())],
            }
        );
    }
    if let Some(cli) = redis_cli(&["XLEN", stream_key.as_text().unwrap()]) {
        assert_eq!(cli, "1");
    }

    // 7. Command console: PING and GET.
    step(cx, window, |window, cx| window.click("redis-console", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-console-input").is_some()
    });
    fill_input(cx, window, "redis-console-input", "PING");
    step(cx, window, |window, cx| {
        window.click("redis-console-run", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-console-output").contains("PONG")
    });
    fill_input(
        cx,
        window,
        "redis-console-input",
        &format!("GET \"{str_key}\""),
    );
    step(cx, window, |window, cx| {
        window.click("redis-console-run", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-console-output").contains("\"edited string\"")
    });

    // 8. Non-Production in-place delete of str_key.
    let str_tab_id = ElementId::from(SharedString::from(format!("tab:db0:{str_key}")));
    // The strip follows the newest tab; scroll back to the first one.
    step(cx, window, |window, cx| {
        let start = ScrollDelta::Pixels(point(px(4000.), px(0.)));
        window.scroll("tab-strip", start, cx);
    });
    step(cx, window, |window, cx| {
        window.click(str_tab_id.clone(), cx)
    });
    step(cx, window, |window, cx| {
        window.click("redis-delete-key", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-delete-confirm-bar").is_some());
        assert!(window.try_find("redis-prod-delete-dialog").is_none());
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("redis-delete-confirm", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(str_tab_id.clone()).is_none()
    });
    {
        let v = verifier.clone();
        let k = str_key.clone();
        assert_eq!(block(async move { v.inspect(&k).await.unwrap() }), None);
    }
    if let Some(cli) = redis_cli(&["EXISTS", str_key.as_text().unwrap()]) {
        assert_eq!(cli, "0");
    }
}

/// A Production Redis connection routes key deletes through Review & apply
/// with an explicit confirmation checkbox before Apply turns on.
#[gpui_kit::test]
fn production_delete_requires_review_and_apply_tick(cx: &mut TestAppContext) {
    if !live() {
        return;
    }

    let verifier = dev_redis_driver(0);
    let prefix = unique_prefix("prod");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();
    let prod_key = guard.track(0, format!("{prefix}secret"));

    {
        let v = verifier.clone();
        let k = prod_key.clone();
        block(async move {
            v.set_string(&k, "keep safe", false).await.unwrap();
        });
    }

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), true);

    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });
    let folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder_id.clone(), cx));
    let key_id = ElementId::from(SharedString::from(format!("redis-key:{prod_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(key_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(key_id, cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "String"
    });

    // Request delete -> opens Review & apply modal, NOT inline confirm bar.
    step(cx, window, |window, cx| {
        window.click("redis-delete-key", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-delete-confirm-bar").is_none());
        assert!(window.try_find("redis-prod-delete-dialog").is_some());
        assert_eq!(
            window.find("redis-prod-delete-apply").disabled(),
            Some(true),
            "Apply must stay disabled until ticked"
        );
    })
    .unwrap();

    // Clicking disabled Apply does not delete the key.
    step(cx, window, |window, cx| {
        window.click("redis-prod-delete-apply", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-prod-delete-dialog").is_some());
    })
    .unwrap();
    {
        let v = verifier.clone();
        let k = prod_key.clone();
        assert!(block(async move { v.inspect(&k).await.unwrap() }).is_some());
    }

    // Tick the confirmation box -> Apply enables -> deletes key.
    step(cx, window, |window, cx| {
        window.click("redis-prod-delete-check", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert_ne!(
            window.find("redis-prod-delete-apply").disabled(),
            Some(true),
            "Apply should enable once ticked"
        );
    })
    .unwrap();
    let tab_id = ElementId::from(SharedString::from(format!("tab:db0:{prod_key}")));
    step(cx, window, |window, cx| {
        window.click("redis-prod-delete-apply", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-prod-delete-dialog").is_none()
            && window.try_find(tab_id.clone()).is_none()
    });
    {
        let v = verifier.clone();
        let k = prod_key.clone();
        assert_eq!(block(async move { v.inspect(&k).await.unwrap() }), None);
    }
}

#[gpui_kit::test]
fn a_production_delete_closes_the_tab_after_its_window_closed(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let verifier = dev_redis_driver(0);
    let mut guard = RedisKeyGuard::new();
    let key = guard.track(0, format!("{}secret", unique_prefix("prodwin")));
    block({
        let (verifier, key) = (verifier.clone(), key.clone());
        async move { verifier.set_string(&key, "gone", false).await.unwrap() }
    });
    let dir = tempfile::tempdir().unwrap();
    let (fixture, main) = open_redis_connection(cx, dir.path(), true);
    let pattern = key.to_string();
    step(cx, main, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });
    let folder = pattern.trim_end_matches(":secret");
    for row in [
        format!("redis-folder:{folder}"),
        format!("redis-key:{pattern}"),
    ] {
        let row = ElementId::from(SharedString::from(row));
        settle(cx, main, LIVE_WAIT, |window, _| {
            window.try_find(row.clone()).is_some()
        });
        step(cx, main, |window, cx| window.click(row, cx));
    }
    let tab = ElementId::from(SharedString::from(format!("tab:db0:{key}")));
    menu(cx, main, tab.clone(), "Move to new window");
    let second = popped_one(cx, &fixture).window;
    settle(cx, second, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "String"
    });
    step(cx, second, |window, cx| {
        window.click("redis-delete-key", cx)
    });
    step(cx, second, |window, cx| {
        window.click("redis-prod-delete-check", cx)
    });
    leave_before_the_answer(cx, second, "redis-prod-delete-apply");
    settle(cx, main, LIVE_WAIT, |window, _| {
        window.try_find(tab.clone()).is_none()
    });
    assert_eq!(
        block(async move { verifier.inspect(&key).await.unwrap() }),
        None
    );
}

/// Creating a key through the modal opens its tab, and switching databases
/// closes stale key tabs from the previous database.
#[gpui_kit::test]
fn new_key_dialog_creates_key_and_database_switch_closes_stale_tabs(cx: &mut TestAppContext) {
    if !live() {
        return;
    }

    let verifier = dev_redis_driver(0);
    let prefix = unique_prefix("newkey");
    let mut guard = RedisKeyGuard::new();
    let created_key = guard.track(0, format!("{prefix}created"));

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), false);

    step(cx, window, |window, cx| window.click("redis-new-key", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-new-key-dialog").is_some()
    });
    step(cx, window, |window, cx| {
        let mut dialog = window.within("dialog");
        dialog.click("redis-new-key-name", cx);
        dialog.input(created_key.as_text().unwrap(), cx);
        dialog.click("redis-new-key-value", cx);
        dialog.input("fresh value", cx);
        dialog.click("redis-new-key-create", cx);
    });

    let tab_id = ElementId::from(SharedString::from(format!("tab:db0:{created_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-new-key-dialog").is_none()
            && window.try_find(tab_id.clone()).is_some()
            && label(window, "redis-key-type") == "String"
    });
    {
        let v = verifier.clone();
        let k = created_key.clone();
        let details = block(async move { v.inspect(&k).await.unwrap().unwrap() });
        assert_eq!(details.value, RedisValue::String("fresh value".into()));
    }

    // Switch from DB 0 to DB 1 -> DB 0 key tab closes.
    step(cx, window, |window, cx| window.click("redis-db-select", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-db:1").is_some()
    });
    step(cx, window, |window, cx| window.click("redis-db:1", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id.clone()).is_none()
    });
}

/// The breadcrumb as the title bar shows it. The test platform does not
/// paint the title bar, so this reads the shell.
fn breadcrumb(fixture: &Fixture, cx: &mut TestAppContext) -> String {
    cx.update(|cx| fixture.shell.read(cx).breadcrumb(cx).join("  /  "))
}

/// 0.1.0 feedback: with a Redis tab and a Postgres tab open, switching tabs
/// moved the tab but left the breadcrumb and sidebar on the other connection.
#[gpui_kit::test]
fn switching_to_another_connections_tab_moves_the_breadcrumb(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, window) = open_redis_connection(cx, dir.path(), false);
    step(cx, window, |window, cx| window.click("redis-console", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("tab:Console").is_some()
    });

    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new("c-local-dev"),
                    name: "local-dev".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: crate::common::Store::Postgres.config(),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("rail:c-local-dev", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("table:public.type_matrix").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("table:public.type_matrix", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("tab:public.type_matrix").is_some()
    });
    let crumbs = breadcrumb(&fixture, cx);
    assert!(
        crumbs.starts_with("local-dev") && crumbs.ends_with("public.type_matrix"),
        "after opening the table: {crumbs:?}"
    );

    step(cx, window, |window, cx| window.click("tab:Console", cx));
    assert_eq!(
        breadcrumb(&fixture, cx),
        "local-redis  /  Console",
        "after the Redis tab"
    );
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("redis-pattern").is_some(),
            "the sidebar shows the Redis tree"
        );
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click("tab:public.type_matrix", cx)
    });
    let crumbs = breadcrumb(&fixture, cx);
    assert!(
        crumbs.starts_with("local-dev") && crumbs.ends_with("public.type_matrix"),
        "after the Postgres tab: {crumbs}"
    );
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-pattern").is_none());
    })
    .unwrap();
}

/// The bytes of the binary values below, as a Lua expression.
const BLOB_LUA: &str = "string.char(31, 139, 8, 0, 255, 254, 128, 195, 40, 0)";

/// 0.1.0 feedback: a binary String showed as garbled text, and "Save value"
/// wrote that text back over the original bytes. It now shows read-only as
/// hex with no Save, a binary hash value cannot be edited as text, and the
/// stored bytes stay the same.
#[gpui_kit::test]
fn binary_values_show_read_only_and_keep_their_bytes(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let prefix = unique_prefix("binary");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();
    let str_key = guard.track(0, format!("{prefix}str"));
    let hash_key = guard.track(0, format!("{prefix}hash"));
    // The driver writes text only, so the binary values go in through Lua.
    let seeded = redis_cli(&[
        "EVAL",
        &format!(
            "redis.call('SET', KEYS[1], {BLOB_LUA}); return redis.call('HSET', KEYS[2], 'data', {BLOB_LUA}, 'name', 'plain')"
        ),
        "2",
        str_key.as_text().unwrap(),
        hash_key.as_text().unwrap(),
    ]);
    if seeded.is_none() {
        eprintln!("skipped: needs redis-cli in the dev Redis container");
        return;
    }
    let unchanged = |key: &str, read: &str| {
        redis_cli(&[
            "EVAL",
            &format!("return ({read}) == {BLOB_LUA} and 1 or 0"),
            "1",
            key,
        ])
    };

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), false);
    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });
    let folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder_id.clone(), cx));
    let key_id = |k: &RedisKey| ElementId::from(SharedString::from(format!("redis-key:{k}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(key_id(&str_key)).is_some() && window.try_find(key_id(&hash_key)).is_some()
    });

    step(cx, window, |window, cx| window.click(key_id(&str_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-string-binary").is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            label(window, "redis-string-binary"),
            "Binary · 10 bytes · 1f 8b 08 00 ff fe 80 c3 28 00"
        );
        assert!(
            window.try_find("redis-string-save").is_none(),
            "no Save for a binary value"
        );
    })
    .unwrap();

    step(cx, window, |window, cx| window.click(key_id(&hash_key), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-hash-edit:data").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-hash-edit:data", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("redis-hash-edit-input").is_none(),
            "a binary hash value does not open as text"
        );
    })
    .unwrap();

    assert_eq!(
        unchanged(str_key.as_text().unwrap(), "redis.call('GET', KEYS[1])").as_deref(),
        Some("1"),
        "the String's bytes are unchanged"
    );
    assert_eq!(
        unchanged(
            hash_key.as_text().unwrap(),
            "redis.call('HGET', KEYS[1], 'data')"
        )
        .as_deref(),
        Some("1"),
        "the hash value's bytes are unchanged"
    );
}

const BINARY_KEY_SUFFIX_LUA: &str = "string.char(255, 254) .. ':blob'";

#[gpui_kit::test]
fn non_utf8_key_names_open_and_delete_by_raw_bytes(cx: &mut TestAppContext) {
    if !live() {
        return;
    }

    let prefix = unique_prefix("f1b");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();

    let mut binary_bytes = prefix.as_bytes().to_vec();
    binary_bytes.extend_from_slice(&[0xff, 0xfe, b':', b'b', b'l', b'o', b'b']);
    let binary_key = guard.track(0, binary_bytes);
    let literal_key = guard.track(0, format!(r"{prefix}\xff\xfe:blob"));

    let seeded = redis_cli(&[
        "EVAL",
        &format!(
            "redis.call('SET', KEYS[1] .. {BINARY_KEY_SUFFIX_LUA}, 'binary key value'); return redis.call('SET', KEYS[2], 'literal backslash value')"
        ),
        "2",
        &prefix,
        literal_key.as_text().unwrap(),
    ]);
    if seeded.is_none() {
        eprintln!("skipped: needs redis-cli in the dev Redis container");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), false);

    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });

    let root_folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(root_folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(root_folder_id.clone(), cx)
    });

    let binary_folder_id = ElementId::from(SharedString::from(format!(
        r"redis-folder:{folder}:\xff\xfe"
    )));
    let literal_folder_id = ElementId::from(SharedString::from(format!(
        r"redis-folder:{folder}:\\xff\\xfe"
    )));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(binary_folder_id.clone()).is_some()
            && window.try_find(literal_folder_id.clone()).is_some()
    });

    step(cx, window, |window, cx| {
        window.click(binary_folder_id.clone(), cx)
    });
    let binary_key_id = ElementId::from(SharedString::from(format!("redis-key:{binary_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(binary_key_id.clone()).is_some()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, binary_key_id.clone()), binary_key.to_string());
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click(binary_key_id.clone(), cx)
    });
    let binary_tab_id = ElementId::from(SharedString::from(format!("tab:db0:{binary_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(binary_tab_id.clone()).is_some()
            && label(window, "redis-key-type") == "String"
            && label(window, "redis-string-value") == "binary key value"
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "redis-key-name"), binary_key.to_string());
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click(literal_folder_id.clone(), cx)
    });
    let literal_key_id = ElementId::from(SharedString::from(format!("redis-key:{literal_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(literal_key_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(literal_key_id.clone(), cx)
    });
    let literal_tab_id = ElementId::from(SharedString::from(format!("tab:db0:{literal_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(literal_tab_id.clone()).is_some()
            && label(window, "redis-string-value") == "literal backslash value"
    });

    step(cx, window, |window, cx| {
        let start = ScrollDelta::Pixels(point(px(4000.), px(0.)));
        window.scroll("tab-strip", start, cx);
    });
    step(cx, window, |window, cx| {
        window.click(binary_tab_id.clone(), cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-name") == binary_key.to_string()
    });

    step(cx, window, |window, cx| {
        window.click("redis-delete-key", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-delete-confirm-bar").is_some());
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("redis-delete-confirm", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(binary_tab_id.clone()).is_none()
            && window.try_find(binary_key_id.clone()).is_none()
    });

    assert_eq!(
        redis_cli(&[
            "EVAL",
            &format!("return redis.call('EXISTS', KEYS[1] .. {BINARY_KEY_SUFFIX_LUA})"),
            "1",
            &prefix,
        ])
        .as_deref(),
        Some("0"),
        "non-UTF-8 key must be deleted from Redis"
    );
    assert_eq!(
        redis_cli(&["EXISTS", literal_key.as_text().unwrap()]).as_deref(),
        Some("1"),
        "literal backslash sibling key must stay intact"
    );
}

#[gpui_kit::test]
fn non_utf8_key_deletes_through_production_guard(cx: &mut TestAppContext) {
    if !live() {
        return;
    }

    let prefix = unique_prefix("f1b_prod");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();

    let mut binary_bytes = prefix.as_bytes().to_vec();
    binary_bytes.extend_from_slice(&[0xff, 0xfe, b':', b'b', b'l', b'o', b'b']);
    let binary_key = guard.track(0, binary_bytes);

    let seeded = redis_cli(&[
        "EVAL",
        &format!("return redis.call('SET', KEYS[1] .. {BINARY_KEY_SUFFIX_LUA}, 'prod secret')"),
        "1",
        &prefix,
    ]);
    if seeded.is_none() {
        eprintln!("skipped: needs redis-cli in the dev Redis container");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), true);

    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });

    let root_folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(root_folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(root_folder_id.clone(), cx)
    });

    let binary_folder_id = ElementId::from(SharedString::from(format!(
        r"redis-folder:{folder}:\xff\xfe"
    )));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(binary_folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(binary_folder_id.clone(), cx)
    });

    let binary_key_id = ElementId::from(SharedString::from(format!("redis-key:{binary_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(binary_key_id.clone()).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(binary_key_id.clone(), cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "String"
            && label(window, "redis-string-value") == "prod secret"
    });

    step(cx, window, |window, cx| {
        window.click("redis-delete-key", cx)
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-prod-delete-dialog").is_some());
        assert_eq!(
            window.find("redis-prod-delete-apply").disabled(),
            Some(true)
        );
    })
    .unwrap();

    step(cx, window, |window, cx| {
        window.click("redis-prod-delete-check", cx)
    });
    let binary_tab_id = ElementId::from(SharedString::from(format!("tab:db0:{binary_key}")));
    step(cx, window, |window, cx| {
        window.click("redis-prod-delete-apply", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-prod-delete-dialog").is_none()
            && window.try_find(binary_tab_id.clone()).is_none()
    });

    assert_eq!(
        redis_cli(&[
            "EVAL",
            &format!("return redis.call('EXISTS', KEYS[1] .. {BINARY_KEY_SUFFIX_LUA})"),
            "1",
            &prefix,
        ])
        .as_deref(),
        Some("0"),
        "Production delete must remove the non-UTF-8 key by raw bytes"
    );
}

#[gpui_kit::test]
fn inline_editors_match_redis_12px_mono_labels(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let verifier = dev_redis_driver(0);
    let prefix = unique_prefix("f15");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();

    let hash_key = guard.track(0, format!("{prefix}hash"));
    let list_key = guard.track(0, format!("{prefix}list"));
    let zset_key = guard.track(0, format!("{prefix}zset"));

    {
        let v = verifier.clone();
        let (hk, lk, zk) = (hash_key.clone(), list_key.clone(), zset_key.clone());
        block(async move {
            v.hash_set(&hk, "name", "alpha_value").await.unwrap();
            v.list_push(&lk, "list_item_val", false).await.unwrap();
            v.zset_add(&zk, "alice", 12345.0).await.unwrap();
        });
    }

    let dir = tempfile::tempdir().unwrap();
    let (fixture, window) = open_redis_connection(cx, dir.path(), false);

    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });
    let folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder_id.clone(), cx));

    let assert_12px = |cx: &mut TestAppContext, expected_text: &str| {
        cx.update_window(window, |_, _, cx| {
            let view = fixture
                .shell
                .read(cx)
                .active_redis_key_view()
                .expect("redis key tab is active");
            let input = view
                .read(cx)
                .active_inline_input()
                .expect("redis inline editor is open");
            let state = input.read(cx);
            assert_eq!(state.value().as_ref(), expected_text);
            let bounds = state
                .range_to_bounds(&(0..expected_text.len()))
                .expect("redis editor text is laid out");
            let expected_width = px(0.6 * 12.0 * expected_text.len() as f32);
            assert!(
                (bounds.size.width - expected_width).abs() < px(0.1),
                "expected 12 px glyph width {expected_width:?} for {expected_text:?}, got {:?}",
                bounds.size.width
            );
        })
        .unwrap();
    };

    // Hash inline editor
    let hash_id = ElementId::from(SharedString::from(format!("redis-key:{hash_key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(hash_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(hash_id.clone(), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-hash-edit:name").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-hash-edit:name", cx)
    });
    assert_12px(cx, "alpha_value");
    fill_input(cx, window, "redis-hash-edit-input", "beta_value");
    step(cx, window, |window, cx| {
        window.click("redis-hash-save:name", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-hash-edit-input").is_none()
            && window.try_find("redis-hash-edit:name").is_some()
    });

    // List inline editor
    let list_id = ElementId::from(SharedString::from(format!("redis-key:{list_key}")));
    step(cx, window, |window, cx| window.click(list_id.clone(), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-list-edit:0").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-list-edit:0", cx)
    });
    assert_12px(cx, "list_item_val");
    fill_input(cx, window, "redis-list-edit-input", "updated_item");
    step(cx, window, |window, cx| {
        window.click("redis-list-save:0", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-list-edit-input").is_none()
            && window.try_find("redis-list-edit:0").is_some()
    });

    // ZSet inline score editor
    let zset_id = ElementId::from(SharedString::from(format!("redis-key:{zset_key}")));
    step(cx, window, |window, cx| window.click(zset_id.clone(), cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-zset-edit:alice").is_some()
    });
    step(cx, window, |window, cx| {
        window.click("redis-zset-edit:alice", cx)
    });
    assert_12px(cx, "12345");
    fill_input(cx, window, "redis-zset-edit-score", "67890");
    step(cx, window, |window, cx| {
        window.click("redis-zset-save:alice", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-zset-edit-score").is_none()
            && window.try_find("redis-zset-edit:alice").is_some()
    });
}

/// The shell took the keyboard back from a console as it opened, so what the
/// user typed went nowhere.
#[gpui_kit::test]
fn the_console_takes_the_keyboard_when_it_shows(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (_fixture, window) = open_redis_connection(cx, dir.path(), false);
    let type_and_read = |cx: &mut TestAppContext, command: &str, reply: &str| {
        step(cx, window, |window, cx| window.input(command, cx));
        step(cx, window, |window, cx| window.press("enter", cx));
        settle(cx, window, LIVE_WAIT, |window, _| {
            label(window, "redis-console-output").contains(reply)
        });
    };
    step(cx, window, |window, cx| window.click("redis-console", cx));
    type_and_read(cx, "PING", "PONG");

    // From the sidebar's pattern field back to the tab.
    step(cx, window, |window, cx| window.click("redis-pattern", cx));
    step(cx, window, |window, cx| window.click("tab:Console", cx));
    type_and_read(cx, "ECHO back", "back");
}
