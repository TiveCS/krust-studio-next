use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::atomic::{AtomicU16, AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use redis::{
    AsyncConnectionConfig, ConnectionAddr, IntoConnectionInfo as _, RedisConnectionInfo,
    RedisFuture, aio::MultiplexedConnection, io::AsyncDNSResolver,
};
use tokio::sync::{Mutex, MutexGuard};

use super::{
    CommandReply, KeyDetails, KeyType, RedisBytes, RedisError, RedisKey, RedisValue, ScanPage,
    StreamEntry, Ttl, command,
};
use crate::model::{RedisConfig, Secret};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const LIST_PREVIEW_END: isize = 499;
const ZSET_PREVIEW_END: isize = 499;
const STREAM_PREVIEW_COUNT: usize = 200;
const MAX_SCAN_STEPS: usize = 500;

static SENTINEL_SEQ: AtomicU64 = AtomicU64::new(0);

struct FixedAddrResolver(SocketAddr);

impl AsyncDNSResolver for FixedAddrResolver {
    fn resolve<'a, 'b: 'a>(
        &'a self,
        _host: &'b str,
        _port: u16,
    ) -> RedisFuture<'a, Box<dyn Iterator<Item = SocketAddr> + Send + 'a>> {
        let addr = self.0;
        Box::pin(async move {
            Ok(Box::new(std::iter::once(addr)) as Box<dyn Iterator<Item = SocketAddr> + Send>)
        })
    }
}

struct RedisConn {
    conn: MultiplexedConnection,
    db: u16,
}

/// Async Redis driver backed by a single multiplexed connection serialized on
/// a mutex so logical database selection (`SELECT`) stays consistent across
/// calls.
pub struct RedisDriver {
    inner: Mutex<RedisConn>,
    current_db: AtomicU16,
}

#[derive(Clone, Copy)]
pub struct RedisDb<'a> {
    driver: &'a RedisDriver,
    db: u16,
}

impl RedisDriver {
    /// Connects directly to `config.host` on `config.port`.
    ///
    /// Run this on the core tokio runtime ([`crate::spawn`]).
    pub async fn connect(
        config: &RedisConfig,
        password: Option<&Secret>,
    ) -> Result<Self, RedisError> {
        Self::connect_via(config, password, None).await
    }

    pub(crate) async fn connect_via(
        config: &RedisConfig,
        password: Option<&Secret>,
        tunnel_addr: Option<SocketAddr>,
    ) -> Result<Self, RedisError> {
        let db = u16::try_from(config.database).map_err(|_| {
            RedisError::InvalidInput(format!(
                "database index {} is out of range",
                config.database
            ))
        })?;
        let addr = if config.tls {
            ensure_rustls_provider();
            ConnectionAddr::TcpTls {
                host: config.host.clone(),
                port: config.port,
                insecure: false,
                tls_params: None,
            }
        } else {
            ConnectionAddr::Tcp(config.host.clone(), config.port)
        };

        let mut redis_settings = RedisConnectionInfo::default().set_db(i64::from(db));
        if let Some(username) = config
            .username
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            redis_settings = redis_settings.set_username(username);
        }
        if let Some(password) = password
            .map(Secret::expose)
            .filter(|secret| !secret.is_empty())
        {
            redis_settings = redis_settings.set_password(password);
        }

        let info = addr
            .into_connection_info()
            .map_err(map_error)?
            .set_redis_settings(redis_settings);
        let client = redis::Client::open(info).map_err(map_error)?;
        let mut async_cfg = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(CONNECT_TIMEOUT))
            .set_response_timeout(Some(RESPONSE_TIMEOUT));
        if let Some(tunnel_addr) = tunnel_addr {
            async_cfg = async_cfg.set_dns_resolver(FixedAddrResolver(tunnel_addr));
        }
        let conn = client
            .get_multiplexed_async_connection_with_config(&async_cfg)
            .await
            .map_err(map_error)?;

        Ok(Self {
            inner: Mutex::new(RedisConn { conn, db }),
            current_db: AtomicU16::new(db),
        })
    }

    pub fn on_db(&self, db: u16) -> RedisDb<'_> {
        RedisDb { driver: self, db }
    }

    async fn lock_db(
        &self,
        expected: Option<u16>,
    ) -> Result<MutexGuard<'_, RedisConn>, RedisError> {
        let guard = self.inner.lock().await;
        if let Some(db) = expected
            && guard.db != db
        {
            return Err(RedisError::InvalidInput(format!(
                "active database changed to DB {} (this tab is for DB {db})",
                guard.db
            )));
        }
        Ok(guard)
    }

    pub async fn server_version(&self) -> Result<String, RedisError> {
        let mut guard = self.inner.lock().await;
        let info: String = redis::cmd("INFO")
            .arg("server")
            .query_async(&mut guard.conn)
            .await
            .map_err(map_error)?;
        Ok(parse_server_version(&info))
    }

    pub async fn db_count(&self) -> Result<u16, RedisError> {
        let mut guard = self.inner.lock().await;
        let result: Result<redis::Value, _> = redis::cmd("CONFIG")
            .arg("GET")
            .arg("databases")
            .query_async(&mut guard.conn)
            .await;
        let count = match result {
            Ok(value) => parse_db_count(&value).unwrap_or(16),
            Err(_) => 16,
        };
        Ok(count)
    }

    pub fn current_db(&self) -> u16 {
        self.current_db.load(Ordering::Relaxed)
    }

    pub async fn select_db(&self, db: u16) -> Result<(), RedisError> {
        let mut guard = self.inner.lock().await;
        redis::cmd("SELECT")
            .arg(db)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)?;
        guard.db = db;
        self.current_db.store(db, Ordering::Relaxed);
        Ok(())
    }

    pub async fn dbsize(&self) -> Result<u64, RedisError> {
        self.dbsize_in(None).await
    }

    /// Pages through keys using `SCAN <cursor> MATCH <pattern> COUNT <hint>`.
    /// Never calls `KEYS`.
    pub async fn scan_page(
        &self,
        pattern: &str,
        cursor: u64,
        target_count: usize,
    ) -> Result<ScanPage, RedisError> {
        self.scan_page_in(None, pattern, cursor, target_count).await
    }

    pub async fn inspect(&self, key: &RedisKey) -> Result<Option<KeyDetails>, RedisError> {
        self.inspect_in(None, key).await
    }

    pub async fn set_string(
        &self,
        key: &RedisKey,
        value: &str,
        keep_ttl: bool,
    ) -> Result<(), RedisError> {
        self.set_string_in(None, key, value, keep_ttl).await
    }

    pub async fn hash_set(
        &self,
        key: &RedisKey,
        field: impl AsRef<[u8]>,
        value: &str,
    ) -> Result<(), RedisError> {
        self.hash_set_in(None, key, field.as_ref(), value).await
    }

    pub async fn hash_del(
        &self,
        key: &RedisKey,
        field: impl AsRef<[u8]>,
    ) -> Result<(), RedisError> {
        self.hash_del_in(None, key, field.as_ref()).await
    }

    pub async fn list_set(
        &self,
        key: &RedisKey,
        index: i64,
        value: &str,
    ) -> Result<(), RedisError> {
        self.list_set_in(None, key, index, value).await
    }

    pub async fn list_push(
        &self,
        key: &RedisKey,
        value: &str,
        head: bool,
    ) -> Result<(), RedisError> {
        self.list_push_in(None, key, value, head).await
    }

    /// Removes the list item at exact `index` atomically (`MULTI`: `LSET` to a
    /// unique sentinel, `LREM 1` on the sentinel, `EXEC`), so duplicate values
    /// never delete the wrong slot.
    pub async fn list_remove_at(&self, key: &RedisKey, index: usize) -> Result<(), RedisError> {
        self.list_remove_at_in(None, key, index).await
    }

    pub async fn set_add(&self, key: &RedisKey, member: &str) -> Result<(), RedisError> {
        self.set_add_in(None, key, member).await
    }

    pub async fn set_remove(
        &self,
        key: &RedisKey,
        member: impl AsRef<[u8]>,
    ) -> Result<(), RedisError> {
        self.set_remove_in(None, key, member.as_ref()).await
    }

    pub async fn zset_add(
        &self,
        key: &RedisKey,
        member: impl AsRef<[u8]>,
        score: f64,
    ) -> Result<(), RedisError> {
        self.zset_add_in(None, key, member.as_ref(), score).await
    }

    pub async fn zset_remove(
        &self,
        key: &RedisKey,
        member: impl AsRef<[u8]>,
    ) -> Result<(), RedisError> {
        self.zset_remove_in(None, key, member.as_ref()).await
    }

    pub async fn stream_add(
        &self,
        key: &RedisKey,
        id: &str,
        fields: &[(String, String)],
    ) -> Result<String, RedisError> {
        self.stream_add_in(None, key, id, fields).await
    }

    pub async fn stream_del(&self, key: &RedisKey, id: &str) -> Result<(), RedisError> {
        self.stream_del_in(None, key, id).await
    }

    pub async fn set_ttl(&self, key: &RedisKey, seconds: Option<u64>) -> Result<(), RedisError> {
        self.set_ttl_in(None, key, seconds).await
    }

    pub async fn rename_key(&self, key: &RedisKey, new_key: &RedisKey) -> Result<(), RedisError> {
        self.rename_key_in(None, key, new_key).await
    }

    pub async fn delete_key(&self, key: &RedisKey) -> Result<u64, RedisError> {
        self.delete_key_in(None, key).await
    }

    async fn dbsize_in(&self, expected: Option<u16>) -> Result<u64, RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("DBSIZE")
            .query_async(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn scan_page_in(
        &self,
        expected: Option<u16>,
        pattern: &str,
        cursor: u64,
        target_count: usize,
    ) -> Result<ScanPage, RedisError> {
        if target_count == 0 {
            let _ = self.lock_db(expected).await?;
            return Ok(ScanPage {
                keys: Vec::new(),
                next_cursor: cursor,
            });
        }
        let pat = if pattern.trim().is_empty() {
            "*"
        } else {
            pattern
        };
        let hint = target_count.clamp(100, 2000);

        let mut guard = self.lock_db(expected).await?;
        let mut keys = Vec::with_capacity(target_count);
        let mut seen = HashSet::with_capacity(target_count);
        let mut cur = cursor;
        let mut steps = 0usize;

        loop {
            let (next_cursor, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                .arg(cur)
                .arg("MATCH")
                .arg(pat)
                .arg("COUNT")
                .arg(hint)
                .query_async(&mut guard.conn)
                .await
                .map_err(map_error)?;
            cur = next_cursor;
            for raw_key in batch {
                let key = RedisKey::new(raw_key);
                if seen.insert(key.clone()) {
                    keys.push(key);
                }
            }
            steps += 1;
            if keys.len() >= target_count || cur == 0 || steps >= MAX_SCAN_STEPS {
                break;
            }
        }

        Ok(ScanPage {
            keys,
            next_cursor: cur,
        })
    }

    async fn inspect_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
    ) -> Result<Option<KeyDetails>, RedisError> {
        let raw_key = key.as_bytes();
        let mut guard = self.lock_db(expected).await?;
        let (raw_type, raw_ttl): (String, i64) = redis::pipe()
            .cmd("TYPE")
            .arg(raw_key)
            .cmd("TTL")
            .arg(raw_key)
            .query_async(&mut guard.conn)
            .await
            .map_err(map_error)?;
        if raw_type == "none" {
            return Ok(None);
        }

        let kind = KeyType::parse(&raw_type);
        let ttl = Ttl::from_raw(raw_ttl);

        let (total_len, value) = match &kind {
            KeyType::String => {
                let (raw_val, strlen): (Option<Vec<u8>>, u64) = redis::pipe()
                    .cmd("GET")
                    .arg(raw_key)
                    .cmd("STRLEN")
                    .arg(raw_key)
                    .query_async(&mut guard.conn)
                    .await
                    .map_err(map_error)?;
                let Some(bytes) = raw_val else {
                    return Ok(None);
                };
                (strlen, RedisValue::String(RedisBytes::new(bytes)))
            }
            KeyType::Hash => {
                let (raw_entries, hlen): (redis::Value, u64) = redis::pipe()
                    .cmd("HGETALL")
                    .arg(raw_key)
                    .cmd("HLEN")
                    .arg(raw_key)
                    .query_async(&mut guard.conn)
                    .await
                    .map_err(map_error)?;
                let mut entries = parse_kv_pairs(&raw_entries)?;
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                (hlen, RedisValue::Hash(entries))
            }
            KeyType::List => {
                let (raw_items, llen): (Vec<Vec<u8>>, u64) = redis::pipe()
                    .cmd("LRANGE")
                    .arg(raw_key)
                    .arg(0)
                    .arg(LIST_PREVIEW_END)
                    .cmd("LLEN")
                    .arg(raw_key)
                    .query_async(&mut guard.conn)
                    .await
                    .map_err(map_error)?;
                let items = raw_items.into_iter().map(RedisBytes::new).collect();
                (llen, RedisValue::List(items))
            }
            KeyType::Set => {
                let (raw_members, scard): (Vec<Vec<u8>>, u64) = redis::pipe()
                    .cmd("SMEMBERS")
                    .arg(raw_key)
                    .cmd("SCARD")
                    .arg(raw_key)
                    .query_async(&mut guard.conn)
                    .await
                    .map_err(map_error)?;
                let mut members: Vec<RedisBytes> =
                    raw_members.into_iter().map(RedisBytes::new).collect();
                members.sort();
                (scard, RedisValue::Set(members))
            }
            KeyType::ZSet => {
                let (raw_entries, zcard): (redis::Value, u64) = redis::pipe()
                    .cmd("ZRANGE")
                    .arg(raw_key)
                    .arg(0)
                    .arg(ZSET_PREVIEW_END)
                    .arg("WITHSCORES")
                    .cmd("ZCARD")
                    .arg(raw_key)
                    .query_async(&mut guard.conn)
                    .await
                    .map_err(map_error)?;
                let entries = parse_zset_pairs(&raw_entries)?;
                (zcard, RedisValue::ZSet(entries))
            }
            KeyType::Stream => {
                let (raw_entries, xlen): (redis::Value, u64) = redis::pipe()
                    .cmd("XRANGE")
                    .arg(raw_key)
                    .arg("-")
                    .arg("+")
                    .arg("COUNT")
                    .arg(STREAM_PREVIEW_COUNT)
                    .cmd("XLEN")
                    .arg(raw_key)
                    .query_async(&mut guard.conn)
                    .await
                    .map_err(map_error)?;
                let entries = parse_stream_entries(&raw_entries)?;
                (xlen, RedisValue::Stream(entries))
            }
            KeyType::Other(other) => (0, RedisValue::Unsupported(other.clone())),
        };

        Ok(Some(KeyDetails {
            key: key.clone(),
            kind,
            ttl,
            total_len,
            value,
        }))
    }

    async fn set_string_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        value: &str,
        keep_ttl: bool,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        let mut cmd = redis::cmd("SET");
        cmd.arg(key.as_bytes()).arg(value);
        if keep_ttl {
            cmd.arg("KEEPTTL");
        }
        cmd.query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn hash_set_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        field: &[u8],
        value: &str,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("HSET")
            .arg(key.as_bytes())
            .arg(field)
            .arg(value)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn hash_del_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        field: &[u8],
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("HDEL")
            .arg(key.as_bytes())
            .arg(field)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn list_set_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        index: i64,
        value: &str,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("LSET")
            .arg(key.as_bytes())
            .arg(index)
            .arg(value)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn list_push_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        value: &str,
        head: bool,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        let op = if head { "LPUSH" } else { "RPUSH" };
        redis::cmd(op)
            .arg(key.as_bytes())
            .arg(value)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn list_remove_at_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        index: usize,
    ) -> Result<(), RedisError> {
        let idx = i64::try_from(index)
            .map_err(|_| RedisError::InvalidInput(format!("list index {index} is out of range")))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SENTINEL_SEQ.fetch_add(1, Ordering::Relaxed);
        let sentinel = format!("__krust_lrem_{}_{}_{}__", std::process::id(), nanos, seq);
        let raw_key = key.as_bytes();

        let mut guard = self.lock_db(expected).await?;
        redis::pipe()
            .atomic()
            .cmd("LSET")
            .arg(raw_key)
            .arg(idx)
            .arg(&sentinel)
            .cmd("LREM")
            .arg(raw_key)
            .arg(1)
            .arg(&sentinel)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn set_add_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        member: &str,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("SADD")
            .arg(key.as_bytes())
            .arg(member)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn set_remove_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        member: &[u8],
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("SREM")
            .arg(key.as_bytes())
            .arg(member)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn zset_add_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        member: &[u8],
        score: f64,
    ) -> Result<(), RedisError> {
        if score.is_nan() {
            return Err(RedisError::InvalidInput("score cannot be NaN".into()));
        }
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("ZADD")
            .arg(key.as_bytes())
            .arg(score)
            .arg(member)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn zset_remove_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        member: &[u8],
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("ZREM")
            .arg(key.as_bytes())
            .arg(member)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn stream_add_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        id: &str,
        fields: &[(String, String)],
    ) -> Result<String, RedisError> {
        if fields.is_empty() {
            return Err(RedisError::InvalidInput(
                "stream entry must include at least one field".into(),
            ));
        }
        let entry_id = if id.trim().is_empty() { "*" } else { id.trim() };
        let mut guard = self.lock_db(expected).await?;
        let mut cmd = redis::cmd("XADD");
        cmd.arg(key.as_bytes()).arg(entry_id);
        for (field, value) in fields {
            cmd.arg(field).arg(value);
        }
        cmd.query_async(&mut guard.conn).await.map_err(map_error)
    }

    async fn stream_del_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        id: &str,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("XDEL")
            .arg(key.as_bytes())
            .arg(id)
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn set_ttl_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        seconds: Option<u64>,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        match seconds {
            Some(secs) => redis::cmd("EXPIRE")
                .arg(key.as_bytes())
                .arg(secs)
                .query_async::<()>(&mut guard.conn)
                .await
                .map_err(map_error),
            None => redis::cmd("PERSIST")
                .arg(key.as_bytes())
                .query_async::<()>(&mut guard.conn)
                .await
                .map_err(map_error),
        }
    }

    async fn rename_key_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
        new_key: &RedisKey,
    ) -> Result<(), RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("RENAME")
            .arg(key.as_bytes())
            .arg(new_key.as_bytes())
            .query_async::<()>(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    async fn delete_key_in(
        &self,
        expected: Option<u16>,
        key: &RedisKey,
    ) -> Result<u64, RedisError> {
        let mut guard = self.lock_db(expected).await?;
        redis::cmd("DEL")
            .arg(key.as_bytes())
            .query_async(&mut guard.conn)
            .await
            .map_err(map_error)
    }

    pub async fn run_command(&self, line: &str) -> Result<CommandReply, RedisError> {
        let args = command::tokenize(line)?;
        if args.is_empty() {
            return Err(RedisError::InvalidInput("command cannot be empty".into()));
        }

        let mut cmd = redis::cmd(&args[0]);
        for arg in &args[1..] {
            cmd.arg(arg);
        }

        let mut guard = self.inner.lock().await;
        match cmd.query_async::<redis::Value>(&mut guard.conn).await {
            Ok(redis::Value::ServerError(err)) => Ok(CommandReply {
                text: format!("(error) {err}"),
                is_error: true,
            }),
            Ok(value) => {
                if args[0].eq_ignore_ascii_case("SELECT")
                    && args.len() == 2
                    && let Ok(new_db) = args[1].parse::<u16>()
                {
                    guard.db = new_db;
                    self.current_db.store(new_db, Ordering::Relaxed);
                }
                Ok(CommandReply {
                    text: command::format_value(&value),
                    is_error: false,
                })
            }
            Err(err) if is_server_error(&err) => Ok(CommandReply {
                text: format!("(error) {err}"),
                is_error: true,
            }),
            Err(err) => Err(map_error(err)),
        }
    }
}

impl RedisDb<'_> {
    pub async fn dbsize(&self) -> Result<u64, RedisError> {
        self.driver.dbsize_in(Some(self.db)).await
    }

    pub async fn scan_page(
        &self,
        pattern: &str,
        cursor: u64,
        target_count: usize,
    ) -> Result<ScanPage, RedisError> {
        self.driver
            .scan_page_in(Some(self.db), pattern, cursor, target_count)
            .await
    }

    pub async fn inspect(&self, key: &RedisKey) -> Result<Option<KeyDetails>, RedisError> {
        self.driver.inspect_in(Some(self.db), key).await
    }

    pub async fn set_string(
        &self,
        key: &RedisKey,
        value: &str,
        keep_ttl: bool,
    ) -> Result<(), RedisError> {
        self.driver
            .set_string_in(Some(self.db), key, value, keep_ttl)
            .await
    }

    pub async fn hash_set(
        &self,
        key: &RedisKey,
        field: impl AsRef<[u8]>,
        value: &str,
    ) -> Result<(), RedisError> {
        self.driver
            .hash_set_in(Some(self.db), key, field.as_ref(), value)
            .await
    }

    pub async fn hash_del(
        &self,
        key: &RedisKey,
        field: impl AsRef<[u8]>,
    ) -> Result<(), RedisError> {
        self.driver
            .hash_del_in(Some(self.db), key, field.as_ref())
            .await
    }

    pub async fn list_set(
        &self,
        key: &RedisKey,
        index: i64,
        value: &str,
    ) -> Result<(), RedisError> {
        self.driver
            .list_set_in(Some(self.db), key, index, value)
            .await
    }

    pub async fn list_push(
        &self,
        key: &RedisKey,
        value: &str,
        head: bool,
    ) -> Result<(), RedisError> {
        self.driver
            .list_push_in(Some(self.db), key, value, head)
            .await
    }

    pub async fn list_remove_at(&self, key: &RedisKey, index: usize) -> Result<(), RedisError> {
        self.driver
            .list_remove_at_in(Some(self.db), key, index)
            .await
    }

    pub async fn set_add(&self, key: &RedisKey, member: &str) -> Result<(), RedisError> {
        self.driver.set_add_in(Some(self.db), key, member).await
    }

    pub async fn set_remove(
        &self,
        key: &RedisKey,
        member: impl AsRef<[u8]>,
    ) -> Result<(), RedisError> {
        self.driver
            .set_remove_in(Some(self.db), key, member.as_ref())
            .await
    }

    pub async fn zset_add(
        &self,
        key: &RedisKey,
        member: impl AsRef<[u8]>,
        score: f64,
    ) -> Result<(), RedisError> {
        self.driver
            .zset_add_in(Some(self.db), key, member.as_ref(), score)
            .await
    }

    pub async fn zset_remove(
        &self,
        key: &RedisKey,
        member: impl AsRef<[u8]>,
    ) -> Result<(), RedisError> {
        self.driver
            .zset_remove_in(Some(self.db), key, member.as_ref())
            .await
    }

    pub async fn stream_add(
        &self,
        key: &RedisKey,
        id: &str,
        fields: &[(String, String)],
    ) -> Result<String, RedisError> {
        self.driver
            .stream_add_in(Some(self.db), key, id, fields)
            .await
    }

    pub async fn stream_del(&self, key: &RedisKey, id: &str) -> Result<(), RedisError> {
        self.driver.stream_del_in(Some(self.db), key, id).await
    }

    pub async fn set_ttl(&self, key: &RedisKey, seconds: Option<u64>) -> Result<(), RedisError> {
        self.driver.set_ttl_in(Some(self.db), key, seconds).await
    }

    pub async fn rename_key(&self, key: &RedisKey, new_key: &RedisKey) -> Result<(), RedisError> {
        self.driver.rename_key_in(Some(self.db), key, new_key).await
    }

    pub async fn delete_key(&self, key: &RedisKey) -> Result<u64, RedisError> {
        self.driver.delete_key_in(Some(self.db), key).await
    }
}

#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange, but the workspace already builds it and aws-lc-rs needs CMake and NASM on Windows"
)]
fn ensure_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn is_server_error(err: &redis::RedisError) -> bool {
    matches!(
        err.kind(),
        redis::ErrorKind::Server(_)
            | redis::ErrorKind::Extension
            | redis::ErrorKind::AuthenticationFailed
    )
}

fn map_error(err: redis::RedisError) -> RedisError {
    if is_server_error(&err) {
        RedisError::Server(err.to_string())
    } else if err.kind() == redis::ErrorKind::InvalidClientConfig {
        RedisError::InvalidInput(err.to_string())
    } else {
        RedisError::Connection(err.to_string())
    }
}

/// A reply as stored bytes: bulk strings exactly, anything else as its text.
fn value_to_bytes(value: &redis::Value) -> RedisBytes {
    match value {
        redis::Value::BulkString(bytes) => RedisBytes::new(bytes.clone()),
        other => RedisBytes::from(value_to_string(other)),
    }
}

fn value_to_string(value: &redis::Value) -> String {
    match value {
        redis::Value::BulkString(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        redis::Value::SimpleString(text) => text.clone(),
        redis::Value::Int(number) => number.to_string(),
        redis::Value::Double(number) => number.to_string(),
        redis::Value::Boolean(flag) => flag.to_string(),
        redis::Value::VerbatimString { text, .. } => text.clone(),
        redis::Value::Nil => String::new(),
        other => command::format_value(other),
    }
}

fn parse_server_version(info: &str) -> String {
    for line in info.lines() {
        let trimmed = line.trim();
        if let Some(version) = trimmed.strip_prefix("redis_version:") {
            let version = version.trim();
            if !version.is_empty() {
                return format!("Redis {version}");
            }
        }
    }
    "Redis".to_owned()
}

fn parse_db_count(value: &redis::Value) -> Option<u16> {
    let raw = match value {
        redis::Value::Array(items) if items.len() >= 2 => value_to_string(&items[1]),
        redis::Value::Map(entries) => entries
            .iter()
            .find(|(k, _)| value_to_string(k).eq_ignore_ascii_case("databases"))
            .map(|(_, v)| value_to_string(v))?,
        _ => return None,
    };
    let parsed = raw.trim().parse::<u16>().ok()?;
    (parsed > 0).then_some(parsed)
}

fn parse_kv_pairs(value: &redis::Value) -> Result<Vec<(RedisBytes, RedisBytes)>, RedisError> {
    match value {
        redis::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len() / 2);
            let mut iter = items.iter();
            while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                out.push((value_to_bytes(k), value_to_bytes(v)));
            }
            Ok(out)
        }
        redis::Value::Map(entries) => Ok(entries
            .iter()
            .map(|(k, v)| (value_to_bytes(k), value_to_bytes(v)))
            .collect()),
        redis::Value::Nil => Ok(Vec::new()),
        other => Err(RedisError::Server(format!(
            "unexpected Redis pair response: {}",
            command::format_value(other)
        ))),
    }
}

fn parse_zset_pairs(value: &redis::Value) -> Result<Vec<(RedisBytes, f64)>, RedisError> {
    let redis::Value::Array(items) = value else {
        return Err(RedisError::Server(format!(
            "unexpected sorted set response: {}",
            command::format_value(value)
        )));
    };
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if matches!(items.first(), Some(redis::Value::Array(_))) {
        let mut out = Vec::with_capacity(items.len());
        for pair in items {
            let redis::Value::Array(parts) = pair else {
                continue;
            };
            if parts.len() >= 2 {
                let member = value_to_bytes(&parts[0]);
                let score = parse_score(&parts[1])?;
                out.push((member, score));
            }
        }
        return Ok(out);
    }
    let mut out = Vec::with_capacity(items.len() / 2);
    let mut iter = items.iter();
    while let (Some(member), Some(score_val)) = (iter.next(), iter.next()) {
        out.push((value_to_bytes(member), parse_score(score_val)?));
    }
    Ok(out)
}

fn parse_score(value: &redis::Value) -> Result<f64, RedisError> {
    match value {
        redis::Value::Double(score) => Ok(*score),
        redis::Value::Int(score) => Ok(*score as f64),
        _ => {
            let raw = value_to_string(value);
            raw.trim().parse::<f64>().map_err(|_| {
                RedisError::Server(format!("invalid sorted set score from server: {raw:?}"))
            })
        }
    }
}

fn parse_stream_entries(value: &redis::Value) -> Result<Vec<StreamEntry>, RedisError> {
    let redis::Value::Array(items) = value else {
        return Err(RedisError::Server(format!(
            "unexpected stream response: {}",
            command::format_value(value)
        )));
    };
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let redis::Value::Array(parts) = item else {
            return Err(RedisError::Server(format!(
                "unexpected stream entry shape: {}",
                command::format_value(item)
            )));
        };
        if parts.len() < 2 {
            return Err(RedisError::Server(
                "incomplete stream entry from server".into(),
            ));
        }
        let id = value_to_string(&parts[0]);
        let fields = parse_kv_pairs(&parts[1])?;
        entries.push(StreamEntry { id, fields });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_redis_version_from_info_output() {
        assert_eq!(
            parse_server_version("# Server\r\nredis_version:7.4.2\r\nredis_mode:standalone\r\n"),
            "Redis 7.4.2"
        );
        assert_eq!(parse_server_version("# Server\n"), "Redis");
    }

    #[test]
    fn parses_db_count_from_array_and_map() {
        let resp2 = redis::Value::Array(vec![
            redis::Value::BulkString(b"databases".to_vec()),
            redis::Value::BulkString(b"32".to_vec()),
        ]);
        assert_eq!(parse_db_count(&resp2), Some(32));

        let resp3 = redis::Value::Map(vec![(
            redis::Value::BulkString(b"databases".to_vec()),
            redis::Value::BulkString(b"8".to_vec()),
        )]);
        assert_eq!(parse_db_count(&resp3), Some(8));

        let empty = redis::Value::Array(vec![]);
        assert_eq!(parse_db_count(&empty), None);
    }

    #[test]
    fn parses_stream_and_zset_values_from_resp() {
        let zset = redis::Value::Array(vec![
            redis::Value::BulkString(b"alice".to_vec()),
            redis::Value::BulkString(b"10.5".to_vec()),
            redis::Value::BulkString(b"bob".to_vec()),
            redis::Value::BulkString(b"25".to_vec()),
        ]);
        assert_eq!(
            parse_zset_pairs(&zset).unwrap(),
            vec![("alice".into(), 10.5), ("bob".into(), 25.0)]
        );

        let stream = redis::Value::Array(vec![redis::Value::Array(vec![
            redis::Value::BulkString(b"1700000000000-0".to_vec()),
            redis::Value::Array(vec![
                redis::Value::BulkString(b"event".to_vec()),
                redis::Value::BulkString(b"login".to_vec()),
            ]),
        ])]);
        assert_eq!(
            parse_stream_entries(&stream).unwrap(),
            vec![StreamEntry {
                id: "1700000000000-0".into(),
                fields: vec![("event".into(), "login".into())],
            }]
        );
    }
}
