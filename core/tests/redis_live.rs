//! Live Redis driver tests and the 1,000,000-key `SCAN` perf measurement.
//!
//! Runs when `KRUST_LIVE=1`, against the dev Redis in `dev/compose.yaml`
//! (`127.0.0.1:16379`, password `krust-dev`). The 1,000,000-key perf test also
//! requires `KRUST_PERF=1`.

use std::{
    collections::HashSet,
    env,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use krust_core::{
    connections::{ConnectError, Session, connect},
    model::{ConnectionConfig, RedisConfig, Secret, SshAuth, SshTunnel},
    redis::{KeyTree, KeyTreeRow, KeyType, RedisDriver, RedisKey, RedisValue, StreamEntry, Ttl},
    ssh::{KnownHosts, SshError},
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

fn perf() -> bool {
    let enabled = env::var("KRUST_PERF").is_ok_and(|value| value == "1");
    if !enabled {
        eprintln!("skipped: set KRUST_PERF=1 to run the 1,000,000-key Redis SCAN benchmark");
    }
    enabled
}

fn dev_redis(database: u32) -> RedisConfig {
    RedisConfig {
        host: "127.0.0.1".into(),
        port: 16379,
        username: None,
        database,
        tls: false,
        ssh: None,
    }
}

fn dev_password() -> Secret {
    Secret::new("krust-dev")
}

fn unique_prefix(label: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("p8_test_{label}_{}_{nanos}:", std::process::id())
}

/// Deletes every registered `(db, key)` on drop, even if a test panics.
struct KeyGuard {
    entries: Vec<(u16, RedisKey)>,
}

impl KeyGuard {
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

impl Drop for KeyGuard {
    fn drop(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut self.entries);
        let _ = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let password = dev_password();
                let Ok(driver) = RedisDriver::connect(&dev_redis(0), Some(&password)).await else {
                    return;
                };
                for (db, key) in entries {
                    if driver.current_db() != db && driver.select_db(db).await.is_err() {
                        continue;
                    }
                    let _ = driver.delete_key(&key).await;
                }
            });
        })
        .join();
    }
}

/// Flushes a scratch Redis logical DB on drop, even if a test panics.
struct DbFlushGuard(u16);

impl Drop for DbFlushGuard {
    fn drop(&mut self) {
        let db = self.0;
        let _ = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let password = dev_password();
                let Ok(driver) =
                    RedisDriver::connect(&dev_redis(u32::from(db)), Some(&password)).await
                else {
                    return;
                };
                let _ = driver.run_command("FLUSHDB").await;
            });
        })
        .join();
    }
}

fn commandstat_calls(info: &str, cmd: &str) -> u64 {
    let prefix = format!("cmdstat_{cmd}:");
    for line in info.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            for field in rest.split(',') {
                if let Some(calls) = field.strip_prefix("calls=") {
                    return calls.trim().parse().unwrap_or(0);
                }
            }
        }
    }
    0
}

#[tokio::test]
async fn dod_step_6_redis_round_trip_all_types_ttl_scan_and_console() {
    if !live() {
        return;
    }

    let password = dev_password();
    let driver = RedisDriver::connect(&dev_redis(0), Some(&password))
        .await
        .expect("connect to dev Redis");
    let verifier = RedisDriver::connect(&dev_redis(0), Some(&password))
        .await
        .expect("connect independent verifier to dev Redis");

    let version = driver.server_version().await.unwrap();
    assert!(
        version.starts_with("Redis 7."),
        "unexpected version: {version}"
    );
    let db_count = driver.db_count().await.unwrap();
    assert!(db_count >= 16, "expected at least 16 DBs, got {db_count}");

    let prefix = unique_prefix("dod6");
    let mut guard = KeyGuard::new();

    let str_key = guard.track(0, format!("{prefix}string"));
    let hash_key = guard.track(0, format!("{prefix}hash"));
    let list_key = guard.track(0, format!("{prefix}list"));
    let set_key = guard.track(0, format!("{prefix}set"));
    let zset_key = guard.track(0, format!("{prefix}zset"));
    let stream_key = guard.track(0, format!("{prefix}stream"));
    let cmd_key = guard.track(0, format!("{prefix}console"));
    let db1_key = guard.track(1, format!("{prefix}db1_only"));

    // 1. String + TTL + KEEPTTL + PERSIST.
    driver.set_string(&str_key, "hello", false).await.unwrap();
    driver.set_ttl(&str_key, Some(600)).await.unwrap();
    let initial_str = verifier.inspect(&str_key).await.unwrap().unwrap();
    assert_eq!(initial_str.kind, KeyType::String);
    assert_eq!(initial_str.total_len, 5);
    assert_eq!(initial_str.value, RedisValue::String("hello".into()));
    assert!(
        matches!(initial_str.ttl, Ttl::Seconds(secs) if secs > 0 && secs <= 600),
        "expected TTL in (0, 600], got {:?}",
        initial_str.ttl
    );

    driver
        .set_string(&str_key, "updated world", true)
        .await
        .unwrap();
    let kept_ttl_str = verifier.inspect(&str_key).await.unwrap().unwrap();
    assert_eq!(
        kept_ttl_str.value,
        RedisValue::String("updated world".into())
    );
    assert_eq!(kept_ttl_str.total_len, 13);
    assert!(
        matches!(kept_ttl_str.ttl, Ttl::Seconds(secs) if secs > 0 && secs <= 600),
        "KEEPTTL should preserve TTL, got {:?}",
        kept_ttl_str.ttl
    );

    driver.set_ttl(&str_key, None).await.unwrap();
    let persisted = verifier.inspect(&str_key).await.unwrap().unwrap();
    assert_eq!(persisted.ttl, Ttl::NoExpiry);

    driver.set_ttl(&str_key, Some(300)).await.unwrap();
    driver
        .set_string(&str_key, "cleared ttl", false)
        .await
        .unwrap();
    let cleared = verifier.inspect(&str_key).await.unwrap().unwrap();
    assert_eq!(cleared.ttl, Ttl::NoExpiry);
    assert_eq!(cleared.value, RedisValue::String("cleared ttl".into()));

    // 2. Hash: HSET (add + edit) and HDEL.
    driver.hash_set(&hash_key, "b_field", "two").await.unwrap();
    driver.hash_set(&hash_key, "a_field", "one").await.unwrap();
    driver
        .hash_set(&hash_key, "c_field", "three")
        .await
        .unwrap();
    driver.hash_set(&hash_key, "b_field", "TWO").await.unwrap();
    driver.hash_del(&hash_key, "c_field").await.unwrap();
    let hash_details = verifier.inspect(&hash_key).await.unwrap().unwrap();
    assert_eq!(hash_details.kind, KeyType::Hash);
    assert_eq!(hash_details.total_len, 2);
    assert_eq!(
        hash_details.value,
        RedisValue::Hash(vec![
            ("a_field".into(), "one".into()),
            ("b_field".into(), "TWO".into()),
        ])
    );

    // 3. List: RPUSH, LPUSH, LSET, and list_remove_at with duplicate values.
    driver.list_push(&list_key, "dup", false).await.unwrap();
    driver.list_push(&list_key, "mid", false).await.unwrap();
    driver.list_push(&list_key, "dup", false).await.unwrap();
    driver.list_push(&list_key, "head", true).await.unwrap();
    driver.list_set(&list_key, 2, "middle").await.unwrap();
    // List is ["head", "dup", "middle", "dup"]. Remove exact index 3 so index 1 stays intact.
    driver.list_remove_at(&list_key, 3).await.unwrap();
    let list_details = verifier.inspect(&list_key).await.unwrap().unwrap();
    assert_eq!(list_details.kind, KeyType::List);
    assert_eq!(list_details.total_len, 3);
    assert_eq!(
        list_details.value,
        RedisValue::List(vec!["head".into(), "dup".into(), "middle".into()])
    );

    // 4. Set: SADD and SREM.
    driver.set_add(&set_key, "zebra").await.unwrap();
    driver.set_add(&set_key, "apple").await.unwrap();
    driver.set_add(&set_key, "mango").await.unwrap();
    driver.set_remove(&set_key, "mango").await.unwrap();
    let set_details = verifier.inspect(&set_key).await.unwrap().unwrap();
    assert_eq!(set_details.kind, KeyType::Set);
    assert_eq!(set_details.total_len, 2);
    assert_eq!(
        set_details.value,
        RedisValue::Set(vec!["apple".into(), "zebra".into()])
    );

    // 5. Sorted Set: ZADD (insert + score update) and ZREM.
    driver.zset_add(&zset_key, "alice", 10.0).await.unwrap();
    driver.zset_add(&zset_key, "bob", 20.5).await.unwrap();
    driver.zset_add(&zset_key, "charlie", 5.0).await.unwrap();
    driver.zset_add(&zset_key, "alice", 30.0).await.unwrap();
    driver.zset_remove(&zset_key, "charlie").await.unwrap();
    let zset_details = verifier.inspect(&zset_key).await.unwrap().unwrap();
    assert_eq!(zset_details.kind, KeyType::ZSet);
    assert_eq!(zset_details.total_len, 2);
    assert_eq!(
        zset_details.value,
        RedisValue::ZSet(vec![("bob".into(), 20.5), ("alice".into(), 30.0)])
    );

    // 6. Stream: XADD and XDEL.
    let id1 = driver
        .stream_add(
            &stream_key,
            "*",
            &[
                ("event".into(), "signup".into()),
                ("user".into(), "1".into()),
            ],
        )
        .await
        .unwrap();
    let id2 = driver
        .stream_add(&stream_key, "*", &[("event".into(), "purchase".into())])
        .await
        .unwrap();
    driver.stream_del(&stream_key, &id1).await.unwrap();
    let stream_details = verifier.inspect(&stream_key).await.unwrap().unwrap();
    assert_eq!(stream_details.kind, KeyType::Stream);
    assert_eq!(stream_details.total_len, 1);
    assert_eq!(
        stream_details.value,
        RedisValue::Stream(vec![StreamEntry {
            id: id2,
            fields: vec![("event".into(), "purchase".into())],
        }])
    );

    // 7. Pattern SCAN without calling KEYS.
    let stats_before = verifier
        .run_command("INFO commandstats")
        .await
        .unwrap()
        .text;
    let keys_calls_before = commandstat_calls(&stats_before, "keys");
    let scan_calls_before = commandstat_calls(&stats_before, "scan");

    let mut scanned = Vec::new();
    let mut cursor = 0u64;
    let pattern = format!("{prefix}*");
    loop {
        let page = driver.scan_page(&pattern, cursor, 100).await.unwrap();
        let page_unique: HashSet<&RedisKey> = page.keys.iter().collect();
        assert_eq!(page_unique.len(), page.keys.len(), "page had duplicates");
        scanned.extend(page.keys);
        cursor = page.next_cursor;
        if cursor == 0 {
            break;
        }
    }

    let stats_after = verifier
        .run_command("INFO commandstats")
        .await
        .unwrap()
        .text;
    let keys_calls_after = commandstat_calls(&stats_after, "keys");
    let scan_calls_after = commandstat_calls(&stats_after, "scan");
    assert_eq!(
        keys_calls_after, keys_calls_before,
        "scan_page must never call KEYS"
    );
    assert!(
        scan_calls_after > scan_calls_before,
        "scan_page should execute SCAN"
    );

    let scanned_set: HashSet<&RedisKey> = scanned.iter().collect();
    for expected in [
        &str_key,
        &hash_key,
        &list_key,
        &set_key,
        &zset_key,
        &stream_key,
    ] {
        assert!(
            scanned_set.contains(expected),
            "pattern scan missed {expected} in {scanned:?}"
        );
    }

    let tree = KeyTree::build(&scanned);
    let root_rows = tree.flatten(&HashSet::new());
    let folder_name = prefix.trim_end_matches(':');
    assert_eq!(
        root_rows,
        vec![KeyTreeRow::Folder {
            prefix: folder_name.into(),
            name: folder_name.into(),
            depth: 0,
            open: false,
            count: 6,
        }]
    );

    // 8. Command console + delete_key.
    let ping = driver.run_command("PING").await.unwrap();
    assert!(!ping.is_error);
    assert_eq!(ping.text, "PONG");

    let set_cmd = driver
        .run_command(&format!("SET \"{cmd_key}\" \"hello console\""))
        .await
        .unwrap();
    assert!(!set_cmd.is_error);
    assert_eq!(set_cmd.text, "OK");

    let get_cmd = driver
        .run_command(&format!("GET \"{cmd_key}\""))
        .await
        .unwrap();
    assert!(!get_cmd.is_error);
    assert_eq!(get_cmd.text, "\"hello console\"");

    let bogus = driver.run_command("KRUST_UNKNOWN_CMD").await.unwrap();
    assert!(bogus.is_error, "server error should flag is_error");
    assert!(bogus.text.starts_with("(error)"), "{}", bogus.text);

    assert_eq!(driver.delete_key(&cmd_key).await.unwrap(), 1);
    assert_eq!(verifier.inspect(&cmd_key).await.unwrap(), None);

    // 9. Database selector + console SELECT sync.
    assert_eq!(driver.current_db(), 0);
    driver.select_db(1).await.unwrap();
    assert_eq!(driver.current_db(), 1);
    driver.set_string(&db1_key, "in db 1", false).await.unwrap();
    assert!(driver.dbsize().await.unwrap() >= 1);
    assert_eq!(verifier.inspect(&db1_key).await.unwrap(), None);

    let select_reply = driver.run_command("SELECT 0").await.unwrap();
    assert!(!select_reply.is_error);
    assert_eq!(driver.current_db(), 0);
}

#[tokio::test]
async fn redis_over_ssh_tunnel_connects_and_runs_commands() {
    if !live() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let known_hosts = KnownHosts::new(dir.path().join("known_hosts"));
    let config = ConnectionConfig::Redis(RedisConfig {
        host: "redis".into(),
        port: 6379,
        username: None,
        database: 0,
        tls: false,
        ssh: Some(SshTunnel {
            host: "127.0.0.1".into(),
            port: 12222,
            user: "krust".into(),
            auth: SshAuth::Password,
        }),
    });
    let password = dev_password();

    let err = connect(
        &config,
        Some(&password),
        Some(&password),
        Some(&known_hosts),
    )
    .await
    .err()
    .expect("first SSH connection should ask to trust the bastion key");
    let ConnectError::Ssh(SshError::UnknownHostKey(key)) = err else {
        panic!("expected UnknownHostKey, got {err:?}");
    };
    known_hosts.trust(&key).unwrap();

    let connected = connect(
        &config,
        Some(&password),
        Some(&password),
        Some(&known_hosts),
    )
    .await
    .expect("connect to Redis over SSH tunnel");
    assert!(
        connected.server.starts_with("Redis 7."),
        "unexpected server: {}",
        connected.server
    );
    assert!(connected.tunnel_addr().is_some());
    let Session::Redis(driver) = &connected.session else {
        panic!("expected a Redis session");
    };
    let reply = driver.run_command("PING").await.unwrap();
    assert!(!reply.is_error);
    assert_eq!(reply.text, "PONG");
}

#[tokio::test]
async fn scan_first_1000_of_1_000_000_keys() {
    if !live() || !perf() {
        return;
    }

    const SCRATCH_DB: u16 = 15;
    const TOTAL_KEYS: usize = 1_000_000;
    const BATCH_KEYS: usize = 5_000;
    const RUNS: usize = 11;

    let _flush_guard = DbFlushGuard(SCRATCH_DB);
    let password = dev_password();

    // Seed 1,000,000 keys into scratch DB 15 via pipelined MSET batches.
    let addr = redis::ConnectionAddr::Tcp("127.0.0.1".into(), 16379);
    let info = redis::IntoConnectionInfo::into_connection_info(addr)
        .unwrap()
        .set_redis_settings(
            redis::RedisConnectionInfo::default()
                .set_db(i64::from(SCRATCH_DB))
                .set_password(password.expose()),
        );
    let client = redis::Client::open(info).unwrap();
    let cfg = redis::AsyncConnectionConfig::new()
        .set_connection_timeout(Some(Duration::from_secs(10)))
        .set_response_timeout(Some(Duration::from_secs(60)));
    let mut seed_conn = client
        .get_multiplexed_async_connection_with_config(&cfg)
        .await
        .expect("connect seeder to dev Redis DB 15");

    redis::cmd("FLUSHDB")
        .query_async::<()>(&mut seed_conn)
        .await
        .expect("flush scratch DB 15 before seeding");

    let seed_started = Instant::now();
    for base in (0..TOTAL_KEYS).step_by(BATCH_KEYS) {
        let mut cmd = redis::cmd("MSET");
        for i in base..(base + BATCH_KEYS).min(TOTAL_KEYS) {
            let group = i / 1_000;
            cmd.arg(format!("perf:g{group:03}:k{i:06}")).arg("v");
        }
        cmd.query_async::<()>(&mut seed_conn)
            .await
            .expect("seed batch with MSET");
    }
    let seed_elapsed = seed_started.elapsed();

    let driver = RedisDriver::connect(&dev_redis(u32::from(SCRATCH_DB)), Some(&password))
        .await
        .expect("connect RedisDriver to DB 15");
    let dbsize = driver.dbsize().await.unwrap();
    assert_eq!(dbsize, TOTAL_KEYS as u64, "DB 15 must hold 1,000,000 keys");

    // Measure single PING RTT to distinguish network/Podman round-trip from Redis scan time.
    let mut ping_times = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let t0 = Instant::now();
        let reply = driver.run_command("PING").await.unwrap();
        assert_eq!(reply.text, "PONG");
        ping_times.push(t0.elapsed());
    }
    ping_times.sort();

    let stats_before = driver.run_command("INFO commandstats").await.unwrap().text;
    let keys_before = commandstat_calls(&stats_before, "keys");
    let scan_before = commandstat_calls(&stats_before, "scan");

    // Warmup one call, then measure RUNS timed iterations of scan_page("*", 0, 1000).
    let warm = driver.scan_page("*", 0, 1000).await.unwrap();
    assert!(warm.keys.len() >= 1000);
    assert_ne!(warm.next_cursor, 0);

    let mut scan_times = Vec::with_capacity(RUNS);
    let mut tree_times = Vec::with_capacity(RUNS);
    let mut key_counts = Vec::with_capacity(RUNS);

    for _ in 0..RUNS {
        let t0 = Instant::now();
        let page = driver.scan_page("*", 0, 1000).await.unwrap();
        let scan_dt = t0.elapsed();

        assert!(
            page.keys.len() >= 1000,
            "expected at least 1,000 keys, got {}",
            page.keys.len()
        );
        assert_ne!(page.next_cursor, 0, "expected non-zero next cursor");
        let unique: HashSet<&RedisKey> = page.keys.iter().collect();
        assert_eq!(
            unique.len(),
            page.keys.len(),
            "scan_page returned duplicate keys"
        );

        let t_tree = Instant::now();
        let tree = KeyTree::build(&page.keys);
        let rows = tree.flatten(&HashSet::new());
        let tree_dt = t_tree.elapsed();
        assert!(!rows.is_empty());

        scan_times.push(scan_dt);
        tree_times.push(tree_dt);
        key_counts.push(page.keys.len());
    }

    let stats_after = driver.run_command("INFO commandstats").await.unwrap().text;
    let keys_after = commandstat_calls(&stats_after, "keys");
    let scan_after = commandstat_calls(&stats_after, "scan");
    assert_eq!(keys_after, keys_before, "KEYS must never be called");
    assert!(scan_after > scan_before, "SCAN calls must increase");

    scan_times.sort();
    tree_times.sort();

    let ms = |d: Duration| d.as_secs_f64() * 1_000.0;
    println!(
        "seeded {TOTAL_KEYS} keys in {:.2} s (dbsize={dbsize})",
        seed_elapsed.as_secs_f64()
    );
    println!(
        "PING RTT (n={RUNS}): median {:.2} ms, range {:.2}..{:.2} ms",
        ms(ping_times[RUNS / 2]),
        ms(ping_times[0]),
        ms(ping_times[RUNS - 1]),
    );
    println!(
        "scan_page(\"*\", 0, 1000) on 1,000,000 keys (n={RUNS}): median {:.2} ms, range {:.2}..{:.2} ms, keys per call={key_counts:?}, scan_cmds_delta={}, keys_cmds_delta={}",
        ms(scan_times[RUNS / 2]),
        ms(scan_times[0]),
        ms(scan_times[RUNS - 1]),
        scan_after - scan_before,
        keys_after - keys_before,
    );
    println!(
        "KeyTree::build + flatten (n={RUNS}): median {:.3} ms, range {:.3}..{:.3} ms",
        ms(tree_times[RUNS / 2]),
        ms(tree_times[0]),
        ms(tree_times[RUNS - 1]),
    );
}

/// A raw connection for writing and reading exact bytes, which the driver's
/// text-based writes cannot do.
async fn raw_connection() -> redis::aio::MultiplexedConnection {
    let config = dev_redis(0);
    let url = format!(
        "redis://:{}@{}:{}/0",
        dev_password().expose(),
        config.host,
        config.port
    );
    redis::Client::open(url)
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .expect("raw connection to dev Redis")
}

/// 0.1.0 feedback: values that are not UTF-8 came back as lossy text, and
/// saving them wrote that text back. They now come back byte for byte, and
/// a binary field or member is removed by its exact bytes.
#[tokio::test]
async fn binary_values_come_back_byte_for_byte() {
    if !live() {
        return;
    }
    let password = dev_password();
    let driver = RedisDriver::connect(&dev_redis(0), Some(&password))
        .await
        .expect("connect to dev Redis");
    let mut raw = raw_connection().await;
    let prefix = unique_prefix("binary");
    let mut guard = KeyGuard::new();
    // A gzip header and bytes that are not UTF-8 anywhere.
    let blob: Vec<u8> = vec![0x1f, 0x8b, 0x08, 0x00, 0xff, 0xfe, 0x80, 0xc3, 0x28, 0x00];

    let string_key = guard.track(0, format!("{prefix}string"));
    let _: () = redis::cmd("SET")
        .arg(string_key.as_bytes())
        .arg(&blob)
        .query_async(&mut raw)
        .await
        .unwrap();
    let details = driver.inspect(&string_key).await.unwrap().unwrap();
    let RedisValue::String(value) = &details.value else {
        panic!("{details:?}")
    };
    assert_eq!(value.as_bytes(), blob.as_slice());
    assert!(!value.is_text());

    let hash_key = guard.track(0, format!("{prefix}hash"));
    let _: () = redis::cmd("HSET")
        .arg(hash_key.as_bytes())
        .arg(&blob)
        .arg("text field name")
        .arg("binary value")
        .arg(&blob)
        .query_async(&mut raw)
        .await
        .unwrap();
    let details = driver.inspect(&hash_key).await.unwrap().unwrap();
    let RedisValue::Hash(entries) = &details.value else {
        panic!("{details:?}")
    };
    assert!(
        entries
            .iter()
            .any(|(field, value)| field.as_bytes() == blob.as_slice()
                && value.as_text() == Some("text field name"))
    );
    assert!(
        entries
            .iter()
            .any(|(field, value)| field.as_text() == Some("binary value")
                && value.as_bytes() == blob.as_slice())
    );
    driver.hash_del(&hash_key, &blob).await.unwrap();
    let left: Vec<Vec<u8>> = redis::cmd("HKEYS")
        .arg(hash_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(
        left,
        vec![b"binary value".to_vec()],
        "the binary field went"
    );

    let list_key = guard.track(0, format!("{prefix}list"));
    let _: () = redis::cmd("RPUSH")
        .arg(list_key.as_bytes())
        .arg(&blob)
        .query_async(&mut raw)
        .await
        .unwrap();
    let details = driver.inspect(&list_key).await.unwrap().unwrap();
    assert_eq!(
        details.value,
        RedisValue::List(vec![krust_core::redis::RedisBytes::new(blob.clone())])
    );

    let set_key = guard.track(0, format!("{prefix}set"));
    let _: () = redis::cmd("SADD")
        .arg(set_key.as_bytes())
        .arg(&blob)
        .arg("plain")
        .query_async(&mut raw)
        .await
        .unwrap();
    driver.set_remove(&set_key, &blob).await.unwrap();
    let members: Vec<Vec<u8>> = redis::cmd("SMEMBERS")
        .arg(set_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(members, vec![b"plain".to_vec()]);

    let zset_key = guard.track(0, format!("{prefix}zset"));
    let _: () = redis::cmd("ZADD")
        .arg(zset_key.as_bytes())
        .arg(1)
        .arg(&blob)
        .query_async(&mut raw)
        .await
        .unwrap();
    driver.zset_add(&zset_key, &blob, 5.0).await.unwrap();
    let score: f64 = redis::cmd("ZSCORE")
        .arg(zset_key.as_bytes())
        .arg(&blob)
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(score, 5.0, "the score changed on the exact member");
    driver.zset_remove(&zset_key, &blob).await.unwrap();
    let count: u64 = redis::cmd("ZCARD")
        .arg(zset_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(count, 0);

    let stored: Vec<u8> = redis::cmd("GET")
        .arg(string_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(stored, blob, "reading never changed the stored bytes");
}

#[tokio::test]
async fn non_utf8_key_names_round_trip_through_scan_read_rename_and_delete() {
    if !live() {
        return;
    }

    let password = dev_password();
    let driver = RedisDriver::connect(&dev_redis(0), Some(&password))
        .await
        .expect("connect to dev Redis");
    let mut raw = raw_connection().await;
    let prefix = unique_prefix("f1b");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = KeyGuard::new();

    let mut binary_str_bytes = prefix.as_bytes().to_vec();
    binary_str_bytes.extend_from_slice(&[0xff, 0xfe, b':', b'b', b'l', b'o', b'b']);
    let binary_str_key = guard.track(0, binary_str_bytes);

    let mut binary_hash_bytes = prefix.as_bytes().to_vec();
    binary_hash_bytes.extend_from_slice(&[0xff, 0xfe, b':', b'h', b'a', b's', b'h']);
    let binary_hash_key = guard.track(0, binary_hash_bytes);

    let backslash_key = guard.track(0, format!(r"{prefix}\xff\xfe:blob"));
    let renamed_key = guard.track(0, format!("{prefix}renamed:from_binary"));

    let _: () = redis::cmd("SET")
        .arg(binary_str_key.as_bytes())
        .arg("binary key string")
        .query_async(&mut raw)
        .await
        .unwrap();
    let _: () = redis::cmd("HSET")
        .arg(binary_hash_key.as_bytes())
        .arg("role")
        .arg("binary-hash-owner")
        .query_async(&mut raw)
        .await
        .unwrap();
    let _: () = redis::cmd("SET")
        .arg(backslash_key.as_bytes())
        .arg("literal backslash")
        .query_async(&mut raw)
        .await
        .unwrap();

    let mut scanned = Vec::new();
    let mut cursor = 0u64;
    let pattern = format!("{prefix}*");
    loop {
        let page = driver.scan_page(&pattern, cursor, 100).await.unwrap();
        scanned.extend(page.keys);
        cursor = page.next_cursor;
        if cursor == 0 {
            break;
        }
    }

    let scanned_set: HashSet<&RedisKey> = scanned.iter().collect();
    assert!(
        scanned_set.contains(&binary_str_key),
        "SCAN missed exact binary string key in {scanned:?}"
    );
    assert!(
        scanned_set.contains(&binary_hash_key),
        "SCAN missed exact binary hash key in {scanned:?}"
    );
    assert!(
        scanned_set.contains(&backslash_key),
        "SCAN missed literal backslash key in {scanned:?}"
    );
    assert_ne!(
        binary_str_key.display(),
        backslash_key.display(),
        "binary key and literal backslash key must display differently"
    );

    let tree = KeyTree::build(&scanned);
    let expanded: HashSet<String> = [
        folder.clone(),
        format!(r"{folder}:\xff\xfe"),
        format!(r"{folder}:\\xff\\xfe"),
    ]
    .into_iter()
    .collect();
    let rows = tree.flatten(&expanded);
    assert!(rows.contains(&KeyTreeRow::Folder {
        prefix: format!(r"{folder}:\xff\xfe"),
        name: r"\xff\xfe".into(),
        depth: 1,
        open: true,
        count: 2,
    }));
    assert!(rows.contains(&KeyTreeRow::Folder {
        prefix: format!(r"{folder}:\\xff\\xfe"),
        name: r"\\xff\\xfe".into(),
        depth: 1,
        open: true,
        count: 1,
    }));
    assert!(rows.contains(&KeyTreeRow::Key {
        full_key: binary_str_key.clone(),
        name: "blob".into(),
        depth: 2,
    }));
    assert!(rows.contains(&KeyTreeRow::Key {
        full_key: backslash_key.clone(),
        name: "blob".into(),
        depth: 2,
    }));

    let str_details = driver
        .inspect(&binary_str_key)
        .await
        .unwrap()
        .expect("binary string key must open");
    assert_eq!(str_details.key, binary_str_key);
    assert_eq!(str_details.kind, KeyType::String);
    assert_eq!(str_details.ttl, Ttl::NoExpiry);
    assert_eq!(
        str_details.value,
        RedisValue::String("binary key string".into())
    );

    driver.set_ttl(&binary_str_key, Some(300)).await.unwrap();
    let with_ttl = driver.inspect(&binary_str_key).await.unwrap().unwrap();
    assert!(
        matches!(with_ttl.ttl, Ttl::Seconds(secs) if secs > 0 && secs <= 300),
        "expected positive TTL, got {:?}",
        with_ttl.ttl
    );
    let backslash_ttl: i64 = redis::cmd("TTL")
        .arg(backslash_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(backslash_ttl, -1, "backslash key TTL must stay untouched");

    driver.set_ttl(&binary_str_key, None).await.unwrap();
    let persisted = driver.inspect(&binary_str_key).await.unwrap().unwrap();
    assert_eq!(persisted.ttl, Ttl::NoExpiry);

    driver
        .set_string(&binary_str_key, "updated binary key", false)
        .await
        .unwrap();
    let raw_updated: Vec<u8> = redis::cmd("GET")
        .arg(binary_str_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(raw_updated, b"updated binary key");

    let hash_details = driver
        .inspect(&binary_hash_key)
        .await
        .unwrap()
        .expect("binary hash key must open");
    assert_eq!(hash_details.key, binary_hash_key);
    assert_eq!(hash_details.kind, KeyType::Hash);
    assert_eq!(
        hash_details.value,
        RedisValue::Hash(vec![("role".into(), "binary-hash-owner".into())])
    );
    driver
        .hash_set(&binary_hash_key, "extra", "yes")
        .await
        .unwrap();
    let updated_hash = driver.inspect(&binary_hash_key).await.unwrap().unwrap();
    assert_eq!(updated_hash.total_len, 2);

    let backslash_details = driver
        .inspect(&backslash_key)
        .await
        .unwrap()
        .expect("backslash key must stay readable");
    assert_eq!(
        backslash_details.value,
        RedisValue::String("literal backslash".into())
    );

    driver
        .rename_key(&binary_str_key, &renamed_key)
        .await
        .unwrap();
    let old_exists: u64 = redis::cmd("EXISTS")
        .arg(binary_str_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(
        old_exists, 0,
        "original binary key should be gone after RENAME"
    );
    let renamed_details = driver
        .inspect(&renamed_key)
        .await
        .unwrap()
        .expect("renamed key must exist");
    assert_eq!(
        renamed_details.value,
        RedisValue::String("updated binary key".into())
    );
    let backslash_after_rename: Vec<u8> = redis::cmd("GET")
        .arg(backslash_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(backslash_after_rename, b"literal backslash");

    assert_eq!(driver.delete_key(&binary_hash_key).await.unwrap(), 1);
    let hash_exists: u64 = redis::cmd("EXISTS")
        .arg(binary_hash_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(hash_exists, 0);

    assert_eq!(driver.delete_key(&renamed_key).await.unwrap(), 1);
    assert_eq!(driver.delete_key(&backslash_key).await.unwrap(), 1);
    let backslash_exists: u64 = redis::cmd("EXISTS")
        .arg(backslash_key.as_bytes())
        .query_async(&mut raw)
        .await
        .unwrap();
    assert_eq!(backslash_exists, 0);
}
