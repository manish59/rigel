//! Redis used as a data store (GET, HGETALL, SCAN, TYPE, TTL, ...), on top of
//! `rigel_queues::redis_client`.

use std::time::Instant;

use anyhow::{Result, bail};
use rigel_queues::redis_client::{RedisClient, RedisConfig};
use serde_json::Value;

use crate::{Collector, Engine, Limits, Query, ResultSet, SchemaItem, SchemaKind, args_map};

/// Commands that never modify data.
const READ_COMMANDS: &[&str] = &[
    "GET",
    "MGET",
    "GETRANGE",
    "STRLEN",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "EXPIRETIME",
    "PEXPIRETIME",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HMGET",
    "HEXISTS",
    "HSCAN",
    "LRANGE",
    "LLEN",
    "LINDEX",
    "SMEMBERS",
    "SCARD",
    "SISMEMBER",
    "SSCAN",
    "ZRANGE",
    "ZREVRANGE",
    "ZRANGEBYSCORE",
    "ZCARD",
    "ZSCORE",
    "ZRANK",
    "ZCOUNT",
    "ZSCAN",
    "XRANGE",
    "XREVRANGE",
    "XLEN",
    "SCAN",
    "DBSIZE",
    "PING",
    "BITCOUNT",
    "GETBIT",
    "PFCOUNT",
];

/// Commands refused even when writes are allowed (destructive, blocking or server-level).
const NEVER: &[&str] = &[
    "FLUSHALL",
    "FLUSHDB",
    "SHUTDOWN",
    "DEBUG",
    "CONFIG",
    "REPLICAOF",
    "SLAVEOF",
    "MIGRATE",
    "ACL",
    "MODULE",
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "MONITOR",
    "SYNC",
    "PSYNC",
    "KEYS",
    // Server-side scripts can run any command, FLUSHALL included, past this list.
    "EVAL",
    "EVALSHA",
    "EVAL_RO",
    "EVALSHA_RO",
    "FCALL",
    "FCALL_RO",
    "FUNCTION",
    "SCRIPT",
    // Server and cluster administration.
    "SWAPDB",
    "CLIENT",
    "CLUSTER",
    "FAILOVER",
    "SAVE",
    "BGSAVE",
    "BGREWRITEAOF",
];

/// Connection settings for the Redis store driver.
#[derive(Clone)]
pub struct RedisStoreConfig {
    /// Underlying Redis connection (URL, TLS, auth; secrets should come from the environment).
    pub redis: RedisConfig,
    /// Refuse anything not on the read allowlist.
    pub read_only: bool,
    /// Row, byte and time limits.
    pub limits: Limits,
}

impl Default for RedisStoreConfig {
    fn default() -> Self {
        Self {
            redis: RedisConfig::default(),
            read_only: true,
            limits: Limits::default(),
        }
    }
}

impl std::fmt::Debug for RedisStoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisStoreConfig")
            .field("redis", &self.redis)
            .field("read_only", &self.read_only)
            .field("limits", &self.limits)
            .finish()
    }
}

/// Redis store driver.
pub struct RedisStore {
    client: RedisClient,
    read_only: bool,
    limits: Limits,
}

impl std::fmt::Debug for RedisStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisStore")
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

/// Check `cmd` against the allow/deny lists.
fn authorize(cmd: &str, read_only: bool) -> Result<()> {
    let up = cmd.to_ascii_uppercase();
    if NEVER.contains(&up.as_str()) {
        bail!("Redis command {up} is not allowed");
    }
    if read_only && !READ_COMMANDS.contains(&up.as_str()) {
        bail!("Redis command {up} is a write (or unknown); this connection is read-only");
    }
    Ok(())
}

/// True when `cmd` modifies data; an error for commands that are never allowed.
pub fn command_is_write(cmd: &str) -> Result<bool> {
    let up = cmd.to_ascii_uppercase();
    if NEVER.contains(&up.as_str()) {
        bail!("Redis command {up} is not allowed");
    }
    Ok(!READ_COMMANDS.contains(&up.as_str()))
}

/// Turn a query into the argv sent to Redis: `op`, then `target`, then `args` (array of scalars).
fn argv(q: &Query) -> Result<Vec<String>> {
    let mut v = vec![q.op.to_ascii_uppercase()];
    if let Some(t) = &q.target {
        v.push(t.clone());
    }
    match &q.args {
        Value::Null => {}
        Value::Array(a) => {
            for x in a {
                v.push(match x {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => bail!("Redis arguments must be strings or numbers"),
                });
            }
        }
        _ => bail!("Redis arguments must be a JSON array"),
    }
    Ok(v)
}

impl RedisStore {
    /// Connect.
    pub async fn connect(cfg: &RedisStoreConfig) -> Result<Self> {
        Ok(Self {
            client: RedisClient::connect(&cfg.redis).await?,
            read_only: cfg.read_only,
            limits: cfg.limits,
        })
    }

    async fn cmd(&self, args: &[String]) -> Result<Value> {
        tokio::time::timeout(self.limits.timeout, self.client.command(args))
            .await
            .map_err(|_| anyhow::anyhow!("Redis query timed out"))?
    }

    /// One SCAN page. Returns (next cursor, keys).
    async fn scan_page(
        &self,
        cursor: &str,
        pattern: Option<&str>,
        count: usize,
        kind: Option<&str>,
    ) -> Result<(String, Vec<String>)> {
        let mut a: Vec<String> = vec!["SCAN".into(), cursor.into()];
        if let Some(p) = pattern {
            a.extend(["MATCH".into(), p.into()]);
        }
        a.extend(["COUNT".into(), count.to_string()]);
        if let Some(k) = kind {
            a.extend(["TYPE".into(), k.into()]);
        }
        let v = self.cmd(&a).await?;
        let arr = v.as_array().filter(|a| a.len() == 2);
        let Some(arr) = arr else {
            bail!("unexpected SCAN reply");
        };
        let next = match &arr[0] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => bail!("unexpected SCAN cursor"),
        };
        let keys = arr[1]
            .as_array()
            .map(|k| {
                k.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Ok((next, keys))
    }

    /// The end of the time budget of one whole search.
    fn deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::now() + self.limits.timeout
    }

    async fn scan(&self, q: &Query) -> Result<ResultSet> {
        let started = Instant::now();
        let deadline = self.deadline();
        let m = args_map(q)?;
        let pattern = m.get("match").and_then(Value::as_str);
        let kind = m.get("type").and_then(Value::as_str);
        let count = m.get("count").and_then(Value::as_u64).unwrap_or(100);
        let count = count.clamp(1, 1000) as usize;
        let mut col = Collector::new(self.limits);
        let mut cursor = "0".to_owned();
        for page in 0.. {
            if page >= MAX_SCAN_PAGES {
                col.truncated = true;
                break;
            }
            let scanned = self.scan_page(&cursor, pattern, count, kind);
            let Ok(scanned) = tokio::time::timeout_at(deadline, scanned).await else {
                if page == 0 {
                    bail!("Redis query timed out");
                }
                col.truncated = true;
                break;
            };
            let (next, keys) = scanned?;
            for k in keys {
                if !col.push(Value::String(k)) {
                    return Ok(col.finish(0, started));
                }
            }
            if next == "0" {
                break;
            }
            cursor = next;
        }
        Ok(col.finish(0, started))
    }
}

/// Hard ceiling on keys one search may return, whatever the caller asks.
pub const MAX_SEARCH_KEYS: usize = 10_000;
/// Most SCAN calls one search or scan makes, whatever the caller asks.
pub const MAX_SCAN_PAGES: usize = 2_000;
/// Longest SCAN `MATCH` pattern accepted.
pub const MAX_PATTERN_CHARS: usize = 512;
/// Most slow-log entries one read returns.
pub const MAX_SLOWLOG_ENTRIES: usize = 128;

/// A bounded key search (`SCAN MATCH`); never `KEYS`, which blocks the server.
#[derive(Debug, Clone)]
pub struct KeySearch {
    /// Glob pattern (`user:*`); empty means every key.
    pub pattern: String,
    /// Only keys of this type (`string`, `hash`, ...); needs Redis 6 or later.
    pub key_type: Option<String>,
    /// Stop after this many keys (also capped by [`MAX_SEARCH_KEYS`] and the connection's row cap).
    pub max_keys: usize,
    /// Stop after this many SCAN calls: a rare pattern walks the whole keyspace, so this
    /// bounds the work the server does for one search.
    pub max_pages: usize,
    /// `COUNT` hint per SCAN call.
    pub count: usize,
}

impl Default for KeySearch {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            key_type: None,
            max_keys: 200,
            max_pages: 100,
            count: 500,
        }
    }
}

/// Keys found by a search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyScan {
    /// Distinct keys, in scan order.
    pub keys: Vec<String>,
    /// A cap stopped the scan before the keyspace was exhausted.
    pub truncated: bool,
    /// SCAN calls made.
    pub pages: usize,
}

/// Expiry of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ttl {
    /// The key exists and never expires.
    Persistent,
    /// The key does not exist (or expired meanwhile).
    Missing,
    /// Milliseconds left.
    Millis(u64),
}

/// A key and its expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTtl {
    /// Key name.
    pub key: String,
    /// Expiry.
    pub ttl: Ttl,
}

/// One slow-log entry, with sensitive arguments removed (see [`redact_argv`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlowlogEntry {
    /// Entry id.
    pub id: i64,
    /// Unix time the command started, in seconds.
    pub started_at: i64,
    /// Execution time in microseconds.
    pub micros: i64,
    /// The command, redacted.
    pub command: Vec<String>,
    /// Client address, when the server reports one.
    pub client: Option<String>,
}

/// Commands whose arguments are credentials; everything after the name is hidden.
const SECRET_COMMANDS: &[&str] = &[
    "AUTH",
    "HELLO",
    "MIGRATE",
    "CONFIG",
    "ACL",
    "MODULE",
    "SENTINEL",
    // The first argument is a script, a library, a server address or a free-form message.
    "EVAL",
    "EVALSHA",
    "EVAL_RO",
    "EVALSHA_RO",
    "FCALL",
    "FCALL_RO",
    "FUNCTION",
    "SCRIPT",
    "REPLICAOF",
    "SLAVEOF",
    "ECHO",
    "PING",
];

/// Reduce a logged command to its name and first argument (usually the key, with anything that
/// looks like a secret masked); other arguments, which are often values, become a count.
/// Credential, script, replication and echo commands lose all arguments.
pub fn redact_argv(argv: &[String]) -> Vec<String> {
    let clip = |s: &str| -> String {
        if s.chars().count() > 128 {
            let head: String = s.chars().take(128).collect();
            format!("{head}...")
        } else {
            s.to_owned()
        }
    };
    let Some(name) = argv.first() else {
        return Vec::new();
    };
    let mut out = vec![clip(name)];
    if argv.len() == 1 {
        return out;
    }
    if SECRET_COMMANDS.contains(&name.to_ascii_uppercase().as_str()) {
        out.push("***".into());
        return out;
    }
    // Masked before clipping, so a cut token cannot slip past the detectors.
    let first = rigel_secretscan::redact_text(&argv[1]);
    out.push(clip(&rigel_secretscan::mask_credentials(&first, "***")));
    if argv.len() > 2 {
        out.push(format!("(+{} more)", argv.len() - 2));
    }
    out
}

/// Parse a `SLOWLOG GET` reply into redacted entries; malformed entries are skipped.
pub fn parse_slowlog(reply: &Value) -> Vec<SlowlogEntry> {
    let Some(entries) = reply.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|e| {
            let f = e.as_array()?;
            let argv: Vec<String> = f
                .get(3)?
                .as_array()?
                .iter()
                .map(|a| a.as_str().unwrap_or_default().to_owned())
                .collect();
            Some(SlowlogEntry {
                id: f.first()?.as_i64()?,
                started_at: f.get(1)?.as_i64()?,
                micros: f.get(2)?.as_i64()?,
                command: redact_argv(&argv),
                client: f
                    .get(4)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// Order keys by time left (soonest first), then persistent keys, then missing ones.
pub fn sort_by_expiry(items: &mut [KeyTtl]) {
    items.sort_by_key(|k| match k.ttl {
        Ttl::Millis(ms) => (0, ms),
        Ttl::Persistent => (1, 0),
        Ttl::Missing => (2, 0),
    });
}

impl RedisStore {
    /// Find keys matching `search.pattern` with `SCAN`, within the search's caps. Read-only
    /// whatever the connection's write setting.
    pub async fn search_keys(&self, search: &KeySearch) -> Result<KeyScan> {
        self.search_keys_until(search, self.deadline()).await
    }

    async fn search_keys_until(
        &self,
        search: &KeySearch,
        deadline: tokio::time::Instant,
    ) -> Result<KeyScan> {
        if search.pattern.chars().count() > MAX_PATTERN_CHARS {
            bail!("the key pattern is longer than {MAX_PATTERN_CHARS} characters");
        }
        let pattern = Some(search.pattern.as_str()).filter(|p| !p.is_empty() && *p != "*");
        let cap = search
            .max_keys
            .min(MAX_SEARCH_KEYS)
            .min(self.limits.max_rows)
            .max(1);
        let count = search.count.clamp(1, 1000);
        let max_pages = search.max_pages.clamp(1, MAX_SCAN_PAGES);
        let mut bytes = 0usize;
        let mut seen = std::collections::HashSet::new();
        let mut out = KeyScan::default();
        let mut cursor = "0".to_owned();
        loop {
            if out.pages >= max_pages {
                out.truncated = true;
                break;
            }
            let page = self.scan_page(&cursor, pattern, count, search.key_type.as_deref());
            let Ok(page) = tokio::time::timeout_at(deadline, page).await else {
                if out.pages == 0 {
                    bail!("Redis key search timed out");
                }
                out.truncated = true;
                break;
            };
            let (next, keys) = page?;
            out.pages += 1;
            for k in keys {
                if seen.insert(k.clone()) {
                    bytes += k.len();
                    if out.keys.len() >= cap || bytes > self.limits.max_bytes {
                        out.truncated = true;
                        return Ok(out);
                    }
                    out.keys.push(k);
                }
            }
            if next == "0" {
                break;
            }
            cursor = next;
        }
        Ok(out)
    }

    /// Keys matching the search and their remaining time to live (`PTTL`), soonest expiry
    /// first. One extra command per key, so keep `max_keys` modest. Scan and `PTTL` calls share
    /// one time budget (the connection's timeout); keys not reached are left out and the flag set.
    pub async fn key_ttls(&self, search: &KeySearch) -> Result<(Vec<KeyTtl>, bool)> {
        let deadline = self.deadline();
        let found = self.search_keys_until(search, deadline).await?;
        let mut truncated = found.truncated;
        let mut out = Vec::with_capacity(found.keys.len());
        for key in found.keys {
            let args = ["PTTL".into(), key.clone()];
            let Ok(v) = tokio::time::timeout_at(deadline, self.cmd(&args)).await else {
                truncated = true;
                break;
            };
            let v = v?;
            let ttl = match v.as_i64() {
                Some(-1) => Ttl::Persistent,
                Some(n) if n >= 0 => Ttl::Millis(n as u64),
                _ => Ttl::Missing,
            };
            out.push(KeyTtl { key, ttl });
        }
        sort_by_expiry(&mut out);
        Ok((out, truncated))
    }

    /// The latest `count` slow-log entries (newest first), arguments redacted.
    pub async fn slowlog(&self, count: usize) -> Result<Vec<SlowlogEntry>> {
        let n = count.clamp(1, MAX_SLOWLOG_ENTRIES);
        let v = self
            .cmd(&["SLOWLOG".into(), "GET".into(), n.to_string()])
            .await?;
        Ok(parse_slowlog(&v))
    }
}

impl Engine for RedisStore {
    async fn query(&self, q: &Query) -> Result<ResultSet> {
        authorize(&q.op, self.read_only)?;
        let started = Instant::now();
        if q.op.eq_ignore_ascii_case("scan") && matches!(q.args, Value::Object(_) | Value::Null) {
            return self.scan(q).await;
        }
        let v = self.cmd(&argv(q)?).await?;
        let mut col = Collector::new(self.limits);
        let read = READ_COMMANDS.contains(&q.op.to_ascii_uppercase().as_str());
        let mut affected = 0;
        match v {
            Value::Array(items) if read => {
                for i in items {
                    if !col.push(i) {
                        break;
                    }
                }
            }
            Value::Number(n) if !read => affected = n.as_u64().unwrap_or(1),
            other => {
                col.push(other);
            }
        }
        Ok(col.finish(affected, started))
    }

    async fn ping(&self) -> Result<()> {
        self.cmd(&["PING".into()]).await.map(|_| ())
    }

    async fn schema(&self) -> Result<Vec<SchemaItem>> {
        let (_, keys) = self.scan_page("0", None, 200, None).await?;
        let deadline = self.deadline();
        let mut out = Vec::new();
        for k in keys.into_iter().take(self.limits.max_rows) {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let t = self.cmd(&["TYPE".into(), k.clone()]).await?;
            out.push(SchemaItem {
                name: k,
                kind: SchemaKind::Key,
                detail: t.as_str().map(str::to_owned),
            });
        }
        Ok(out)
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn is_write(&self, q: &Query) -> Result<bool> {
        command_is_write(&q.op)
    }

    fn database(&self) -> String {
        "redis".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    async fn read_cmd<R: AsyncBufReadExt + Unpin>(r: &mut R) -> Option<Vec<String>> {
        let mut line = String::new();
        if r.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let n: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut out = Vec::new();
        for _ in 0..n {
            line.clear();
            r.read_line(&mut line).await.ok()?;
            let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            r.read_exact(&mut buf).await.ok()?;
            buf.truncate(len);
            out.push(String::from_utf8_lossy(&buf).into_owned());
        }
        Some(out)
    }

    fn bulk(s: &str) -> String {
        format!("${}\r\n{s}\r\n", s.len())
    }

    /// Minimal RESP2 server with two scan pages; records every command.
    async fn serve(log: Arc<Mutex<Vec<Vec<String>>>>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    while let Some(cmd) = read_cmd(&mut r).await {
                        log.lock().unwrap().push(cmd.clone());
                        let reply = match cmd[0].to_ascii_uppercase().as_str() {
                            "GET" if cmd[1] == "k1" => bulk("v1"),
                            "GET" => "$-1\r\n".into(),
                            "HGETALL" => {
                                format!(
                                    "*4\r\n{}{}{}{}",
                                    bulk("a"),
                                    bulk("1"),
                                    bulk("b"),
                                    bulk("2")
                                )
                            }
                            "TTL" => ":-1\r\n".into(),
                            "PTTL" if cmd[1] == "k1" => ":-1\r\n".into(),
                            "PTTL" if cmd[1] == "k2" => ":-2\r\n".into(),
                            "PTTL" => ":4500\r\n".into(),
                            "SLOWLOG" => format!(
                                "*1\r\n*6\r\n:14\r\n:1700000000\r\n:20000\r\n*3\r\n{}{}{}{}{}",
                                bulk("SET"),
                                bulk("k1"),
                                bulk("hunter2"),
                                bulk("127.0.0.1:5000"),
                                bulk("")
                            ),
                            "TYPE" => "+string\r\n".into(),
                            "SET" => "+OK\r\n".into(),
                            "DEL" => ":1\r\n".into(),
                            "PING" => "+PONG\r\n".into(),
                            "SCAN" if cmd[1] == "0" => {
                                format!("*2\r\n{}*2\r\n{}{}", bulk("7"), bulk("k1"), bulk("k2"))
                            }
                            "SCAN" => format!("*2\r\n{}*1\r\n{}", bulk("0"), bulk("k3")),
                            _ => "-ERR unknown\r\n".into(),
                        };
                        if w.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        format!("redis://{addr}")
    }

    async fn store(read_only: bool, max_rows: usize) -> (RedisStore, Arc<Mutex<Vec<Vec<String>>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let url = serve(log.clone()).await;
        let cfg = RedisStoreConfig {
            redis: RedisConfig {
                url,
                ..RedisConfig::default()
            },
            read_only,
            limits: Limits {
                max_rows,
                ..Limits::default()
            },
        };
        (RedisStore::connect(&cfg).await.unwrap(), log)
    }

    #[tokio::test]
    async fn reads_strings_hashes_ttl() {
        let (s, _) = store(true, 100).await;
        s.ping().await.unwrap();
        let r = s.query(&Query::new("get", Some("k1"))).await.unwrap();
        assert_eq!(r.rows, [json!("v1")]);
        let r = s.query(&Query::new("GET", Some("zz"))).await.unwrap();
        assert_eq!(r.rows, [Value::Null]);
        let r = s.query(&Query::new("hgetall", Some("h"))).await.unwrap();
        assert_eq!(r.rows, [json!("a"), json!("1"), json!("b"), json!("2")]);
        let r = s.query(&Query::new("ttl", Some("k1"))).await.unwrap();
        assert_eq!(r.rows, [json!(-1)]);
    }

    #[tokio::test]
    async fn scan_follows_cursor_and_respects_row_cap() {
        let (s, _) = store(true, 100).await;
        let r = s.query(&Query::new("scan", None)).await.unwrap();
        assert_eq!(r.rows, [json!("k1"), json!("k2"), json!("k3")]);
        assert!(!r.truncated);
        let (s, log) = store(true, 2).await;
        let r = s
            .query(&Query::new("scan", None).with_args(json!({"match": "k*", "count": 10})))
            .await
            .unwrap();
        assert_eq!(r.rows.len(), 2);
        assert!(r.truncated);
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|c| c.join(" ") == "SCAN 0 MATCH k* COUNT 10")
        );
    }

    #[tokio::test]
    async fn schema_lists_keys_with_types() {
        let (s, _) = store(true, 100).await;
        let items = s.schema().await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].detail.as_deref(), Some("string"));
    }

    #[tokio::test]
    async fn read_only_refuses_writes_before_sending() {
        let (s, log) = store(true, 100).await;
        let q = Query::new("set", Some("k")).with_args(json!(["v"]));
        let e = s.query(&q).await.unwrap_err().to_string();
        assert!(e.contains("read-only"), "{e}");
        assert!(!log.lock().unwrap().iter().any(|c| c[0] == "SET"));
        assert!(s.read_only());
    }

    #[tokio::test]
    async fn writes_allowed_but_destructive_commands_never() {
        let (s, log) = store(false, 100).await;
        let q = Query::new("set", Some("k")).with_args(json!(["v"]));
        let r = s.query(&q).await.unwrap();
        assert_eq!(r.rows, [json!("OK")]);
        let r = s.query(&Query::new("del", Some("k"))).await.unwrap();
        assert_eq!(r.affected, 1);
        assert!(s.query(&Query::new("flushall", None)).await.is_err());
        assert!(!log.lock().unwrap().iter().any(|c| c[0] == "FLUSHALL"));
    }

    /// Scripts and functions would run any command past the list, so they are refused
    /// even with writes allowed.
    #[test]
    fn scripts_and_admin_commands_are_never_allowed() {
        for cmd in [
            "eval", "EVALSHA", "fcall", "FUNCTION", "script", "SWAPDB", "client",
        ] {
            assert!(authorize(cmd, false).is_err(), "{cmd}");
            assert!(authorize(cmd, true).is_err(), "{cmd}");
        }
        assert!(authorize("SET", false).is_ok());
        assert!(authorize("GET", true).is_ok());
    }

    #[test]
    fn argv_builds_from_target_and_args() {
        let q = Query::new("hget", Some("h")).with_args(json!(["f", 3]));
        assert_eq!(argv(&q).unwrap(), ["HGET", "h", "f", "3"]);
        assert!(argv(&Query::new("x", None).with_args(json!({"a": 1}))).is_err());
    }

    #[tokio::test]
    async fn search_follows_scan_dedupes_and_caps() {
        let (s, log) = store(true, 100).await;
        let r = s
            .search_keys(&KeySearch {
                pattern: "k*".into(),
                key_type: Some("string".into()),
                ..KeySearch::default()
            })
            .await
            .unwrap();
        assert_eq!(r.keys, ["k1", "k2", "k3"]);
        assert!(!r.truncated);
        assert_eq!(r.pages, 2);
        let first = log
            .lock()
            .unwrap()
            .iter()
            .find(|c| c[0] == "SCAN")
            .cloned()
            .unwrap();
        assert_eq!(
            first,
            ["SCAN", "0", "MATCH", "k*", "COUNT", "500", "TYPE", "string"]
        );

        let r = s
            .search_keys(&KeySearch {
                max_pages: 1,
                ..KeySearch::default()
            })
            .await
            .unwrap();
        assert_eq!((r.keys.len(), r.truncated, r.pages), (2, true, 1));

        let r = s
            .search_keys(&KeySearch {
                max_keys: 2,
                ..KeySearch::default()
            })
            .await
            .unwrap();
        assert_eq!((r.keys.len(), r.truncated), (2, true));
        let too_long = KeySearch {
            pattern: "x".repeat(MAX_PATTERN_CHARS + 1),
            ..KeySearch::default()
        };
        assert!(s.search_keys(&too_long).await.is_err());
    }

    #[tokio::test]
    async fn ttl_listing_sorts_soonest_first_and_never_writes() {
        let (s, log) = store(true, 100).await;
        let (items, truncated) = s.key_ttls(&KeySearch::default()).await.unwrap();
        assert!(!truncated);
        let got: Vec<_> = items.iter().map(|k| (k.key.as_str(), k.ttl)).collect();
        assert_eq!(
            got,
            [
                ("k3", Ttl::Millis(4500)),
                ("k1", Ttl::Persistent),
                ("k2", Ttl::Missing)
            ]
        );
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .all(|c| matches!(c[0].as_str(), "SCAN" | "PTTL" | "CLIENT" | "HELLO"))
        );
    }

    #[tokio::test]
    async fn slowlog_is_read_and_redacted() {
        let (s, log) = store(true, 100).await;
        let e = s.slowlog(10).await.unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].id, e[0].micros), (14, 20000));
        assert_eq!(e[0].command, ["SET", "k1", "(+1 more)"]);
        assert_eq!(e[0].client.as_deref(), Some("127.0.0.1:5000"));
        assert!(!format!("{e:?}").contains("hunter2"));
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|c| c == &["SLOWLOG", "GET", "10"])
        );
    }

    #[test]
    fn redaction_hides_values_and_credentials() {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(redact_argv(&v(&["auth", "pw"])), ["auth", "***"]);
        assert_eq!(redact_argv(&v(&["GET", "k"])), ["GET", "k"]);
        assert_eq!(redact_argv(&v(&["PING"])), ["PING"]);
        assert_eq!(
            redact_argv(&v(&["HSET", "h", "f", "secret"])),
            ["HSET", "h", "(+2 more)"]
        );
        assert!(redact_argv(&[]).is_empty());
        assert!(parse_slowlog(&json!("nope")).is_empty());
        assert!(parse_slowlog(&json!([[1, 2]])).is_empty());
    }

    #[test]
    fn script_replication_and_echo_arguments_are_hidden() {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for name in [
            "EVAL",
            "eval_ro",
            "EVALSHA",
            "evalsha_ro",
            "FCALL",
            "FUNCTION",
            "SCRIPT",
            "REPLICAOF",
            "SLAVEOF",
            "ECHO",
            "PING",
            "SENTINEL",
            "MODULE",
        ] {
            let got = redact_argv(&v(&[name, "pa55word", "x"]));
            assert_eq!(got, [name, "***"], "{name}");
        }
    }

    #[test]
    fn a_secret_in_the_first_argument_is_masked() {
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let got = redact_argv(&["GET".to_owned(), format!("session:{token}")]);
        assert!(!got[1].contains(&token), "{got:?}");
        assert!(got[1].starts_with("session:"), "{got:?}");
    }

    /// A server whose keyspace never ends: every SCAN returns one new key and a cursor, and
    /// `PTTL` takes `pttl_delay`.
    async fn endless(pttl_delay: std::time::Duration, timeout_ms: u64) -> RedisStore {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    let mut n = 0u64;
                    while let Some(cmd) = read_cmd(&mut r).await {
                        let reply = match cmd[0].as_str() {
                            "SCAN" => {
                                n += 1;
                                let key = format!("k{n}");
                                format!("*2\r\n{}*1\r\n{}", bulk("7"), bulk(&key))
                            }
                            "PTTL" => {
                                tokio::time::sleep(pttl_delay).await;
                                ":5\r\n".into()
                            }
                            _ => "+OK\r\n".into(),
                        };
                        if w.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let cfg = RedisStoreConfig {
            redis: RedisConfig {
                url: format!("redis://{addr}"),
                ..RedisConfig::default()
            },
            read_only: true,
            limits: Limits {
                max_rows: usize::MAX,
                timeout: std::time::Duration::from_millis(timeout_ms),
                ..Limits::default()
            },
        };
        RedisStore::connect(&cfg).await.unwrap()
    }

    #[tokio::test]
    async fn scans_have_a_page_ceiling_and_a_total_deadline() {
        let none = std::time::Duration::ZERO;
        let s = endless(none, 60_000).await;
        let all = KeySearch {
            max_keys: usize::MAX,
            max_pages: usize::MAX,
            ..KeySearch::default()
        };
        let r = s.search_keys(&all).await.unwrap();
        assert!(r.truncated && r.pages == MAX_SCAN_PAGES, "{}", r.pages);
        let r = s.query(&Query::new("scan", None)).await.unwrap();
        assert!(r.truncated);
        assert_eq!(r.rows.len(), MAX_SCAN_PAGES);

        let s = endless(none, 200).await;
        let started = Instant::now();
        let r = s.search_keys(&all).await.unwrap();
        assert!(r.truncated);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_ttl_loop_shares_one_deadline() {
        let s = endless(std::time::Duration::from_millis(100), 400).await;
        let search = KeySearch {
            max_keys: 100,
            ..KeySearch::default()
        };
        let started = Instant::now();
        let (items, truncated) = s.key_ttls(&search).await.unwrap();
        assert!(truncated);
        assert!(items.len() < 20, "{}", items.len());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn expiry_order() {
        let k = |key: &str, ttl| KeyTtl {
            key: key.into(),
            ttl,
        };
        let mut v = vec![
            k("a", Ttl::Missing),
            k("b", Ttl::Millis(9)),
            k("c", Ttl::Persistent),
            k("d", Ttl::Millis(2)),
        ];
        sort_by_expiry(&mut v);
        let order: Vec<_> = v.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(order, ["d", "b", "c", "a"]);
    }
}
