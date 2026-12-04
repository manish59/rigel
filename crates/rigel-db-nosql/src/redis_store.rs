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

    async fn scan(&self, q: &Query) -> Result<ResultSet> {
        let started = Instant::now();
        let m = args_map(q)?;
        let pattern = m.get("match").and_then(Value::as_str);
        let kind = m.get("type").and_then(Value::as_str);
        let count = m.get("count").and_then(Value::as_u64).unwrap_or(100) as usize;
        let mut col = Collector::new(self.limits);
        let mut cursor = "0".to_owned();
        loop {
            let (next, keys) = self.scan_page(&cursor, pattern, count, kind).await?;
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
        let mut out = Vec::new();
        for k in keys.into_iter().take(self.limits.max_rows) {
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
}
