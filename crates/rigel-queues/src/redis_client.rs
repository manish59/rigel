//! Redis: pub/sub, Streams (XADD / XREAD / XREADGROUP / XACK) and a generic command runner
//! for assertions (`GET`, `HGETALL`, `TTL`, ...), on top of the `redis` crate.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use futures_util::StreamExt;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Value as Resp};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::wait::{BatchReceive, BoxFuture, Message, MessageSource};

/// How to find the master through Redis Sentinel.
#[derive(Clone, Default)]
pub struct SentinelConfig {
    /// Sentinel addresses (`host:port`), tried in order.
    pub addrs: Vec<String>,
    /// Name of the monitored master.
    pub master: String,
    /// Password for the sentinels themselves, when they require one.
    pub password: Option<String>,
}

/// Connection settings. `Debug` hides passwords.
#[derive(Clone)]
pub struct RedisConfig {
    /// `redis://host:port` or `rediss://host:port` (TLS). Credentials in the URL are honored.
    pub url: String,
    /// ACL user name (overrides the URL).
    pub username: Option<String>,
    /// Password (overrides the URL).
    pub password: Option<String>,
    /// Database index (overrides the URL path).
    pub db: Option<i64>,
    /// PEM CA bundle to trust instead of the system roots.
    pub ca_file: Option<PathBuf>,
    /// PEM client certificate and key for mutual TLS.
    pub client_cert: Option<(PathBuf, PathBuf)>,
    /// Skip certificate verification (insecure; for local testing).
    pub insecure: bool,
    /// Find the master through Sentinel instead of connecting to `url` directly.
    pub sentinel: Option<SentinelConfig>,
    /// Per-attempt connect timeout.
    pub connect_timeout: Duration,
    /// Timeout for ordinary commands (blocking reads add their block time).
    pub command_timeout: Duration,
    /// The environment's host aliases: a server (or a Sentinel-announced master) at an aliased
    /// name is reached at the mapped address. Not applied to `rediss://`, where the host name
    /// is also the TLS server name.
    pub aliases: rigel_model::hosts::HostAliases,
}

impl Default for RedisConfig {
    fn default() -> Self {
        Self {
            url: "redis://127.0.0.1:6379".into(),
            username: None,
            password: None,
            db: None,
            ca_file: None,
            client_cert: None,
            insecure: false,
            sentinel: None,
            connect_timeout: Duration::from_secs(5),
            command_timeout: Duration::from_secs(30),
            aliases: Default::default(),
        }
    }
}

impl std::fmt::Debug for RedisConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisConfig")
            .field("url", &redact_url(&self.url))
            .field("username", &self.username)
            .field("password", &crate::redact(&self.password))
            .field("db", &self.db)
            .field("ca_file", &self.ca_file)
            .field("insecure", &self.insecure)
            .field(
                "sentinel",
                &self.sentinel.as_ref().map(|s| (&s.addrs, &s.master)),
            )
            .finish()
    }
}

/// `url` with any password replaced by `***`.
pub fn redact_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            if u.password().is_some() {
                let _ = u.set_password(Some("***"));
            }
            u.to_string()
        }
        Err(_) => "<invalid url>".into(),
    }
}

/// Whether a Redis URL turns TLS certificate checks off by itself: a `rediss://` URL whose
/// fragment is `insecure` (redis-rs reads `#insecure` that way), RIGEL-AUDIT-099 review.
pub fn url_skips_tls_verification(url: &str) -> bool {
    // Parsed as redis-rs parses it (the `url` crate drops tabs and line breaks anywhere), so
    // an obfuscated `#in\tsecure` is read the same; an unparseable URL never connects.
    url::Url::parse(url.trim())
        .is_ok_and(|u| u.scheme() == "rediss" && u.fragment() == Some("insecure"))
}

impl RedisConfig {
    /// Whether this connection skips TLS certificate checks: `insecure`, or a `rediss://`
    /// URL ending in `#insecure` (for the policy's `forbid_insecure_tls`, RIGEL-AUDIT-099).
    pub fn skips_tls_verification(&self) -> bool {
        self.insecure || url_skips_tls_verification(&self.url)
    }

    /// The URL with overrides (and a Sentinel-resolved host) applied.
    fn effective_url(&self, host_port: Option<(&str, u16)>) -> Result<url::Url> {
        let mut u = url::Url::parse(&self.url).context("invalid Redis URL")?;
        if !matches!(u.scheme(), "redis" | "rediss") {
            bail!("Redis URL must start with redis:// or rediss://");
        }
        if let Some((h, p)) = host_port {
            u.set_host(Some(h))
                .map_err(|e| anyhow!("sentinel host: {e}"))?;
            let _ = u.set_port(Some(p));
        }
        if let Some(n) = &self.username {
            u.set_username(n)
                .map_err(|()| anyhow!("cannot set the user name"))?;
        }
        if let Some(p) = &self.password {
            u.set_password(Some(p))
                .map_err(|()| anyhow!("cannot set the password"))?;
        }
        if let Some(db) = self.db {
            u.set_path(&format!("/{db}"));
        }
        if u.scheme() == "redis"
            && let Some(ip) = u.host_str().and_then(|h| self.aliases.lookup(h))
        {
            u.set_ip_host(ip)
                .map_err(|()| anyhow!("cannot apply the host alias"))?;
        }
        if self.insecure && u.scheme() == "rediss" {
            u.set_fragment(Some("insecure"));
        }
        Ok(u)
    }
}

/// A connected Redis client (cheap to clone; commands are multiplexed on one connection).
#[derive(Clone)]
pub struct RedisClient {
    client: redis::Client,
    conn: MultiplexedConnection,
    cmd_timeout: Duration,
}

impl std::fmt::Debug for RedisClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RedisClient")
    }
}

fn install_crypto() {
    // redis' rustls is built without a provider; ours is aws-lc-rs. Ignore "already set".
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

fn open(cfg: &RedisConfig, u: &url::Url) -> Result<redis::Client> {
    let tls = u.scheme() == "rediss";
    if tls {
        install_crypto();
    }
    if tls && (cfg.ca_file.is_some() || cfg.client_cert.is_some()) {
        let root_cert = cfg
            .ca_file
            .as_ref()
            .map(|p| std::fs::read(p).with_context(|| format!("reading {}", p.display())))
            .transpose()?;
        let client_tls = cfg
            .client_cert
            .as_ref()
            .map(|(c, k)| -> Result<redis::ClientTlsConfig> {
                Ok(redis::ClientTlsConfig {
                    client_cert: std::fs::read(c)
                        .with_context(|| format!("reading {}", c.display()))?,
                    client_key: std::fs::read(k)
                        .with_context(|| format!("reading {}", k.display()))?,
                })
            })
            .transpose()?;
        redis::Client::build_with_tls(
            u.as_str(),
            redis::TlsCertificates {
                client_tls,
                root_cert,
            },
        )
        .context("configuring Redis TLS")
    } else {
        redis::Client::open(u.as_str()).context("configuring Redis client")
    }
}

impl RedisClient {
    /// Connect (resolving the master through Sentinel when configured).
    pub async fn connect(cfg: &RedisConfig) -> Result<Self> {
        let hp = match &cfg.sentinel {
            Some(s) => {
                let (host, port) = resolve_master(cfg, s).await?;
                ensure_resolvable(cfg, &host, port).await?;
                Some((host, port))
            }
            None => None,
        };
        let u = cfg.effective_url(hp.as_ref().map(|(h, p)| (h.as_str(), *p)))?;
        let client = open(cfg, &u)?;
        let conn = client
            .get_multiplexed_async_connection_with_config(
                &AsyncConnectionConfig::new()
                    .set_connection_timeout(Some(cfg.connect_timeout))
                    .set_response_timeout(None),
            )
            .await
            .with_context(|| format!("connecting to {}", redact_url(u.as_str())))?;
        Ok(Self {
            client,
            conn,
            cmd_timeout: cfg.command_timeout,
        })
    }

    async fn run(&self, cmd: redis::Cmd, extra: Duration) -> Result<Resp> {
        let mut c = self.conn.clone();
        tokio::time::timeout(self.cmd_timeout + extra, cmd.query_async::<Resp>(&mut c))
            .await
            .map_err(|_| anyhow!("Redis command timed out"))?
            .map_err(|e| anyhow!("{e}"))
    }

    /// Run any command (`["GET", "k"]`, `["HGETALL", "h"]`) and return the reply as JSON.
    /// Binary bulk strings come back as `"base64:..."`; maps as objects.
    pub async fn command(&self, args: &[String]) -> Result<Value> {
        let (name, rest) = args.split_first().context("empty Redis command")?;
        let mut c = redis::cmd(name);
        for a in rest {
            c.arg(a.as_bytes());
        }
        // Blocking commands (BLPOP, XREAD BLOCK ...) carry their own wait.
        let extra = block_secs(args).map_or(Duration::ZERO, Duration::from_secs_f64);
        Ok(resp_to_json(self.run(c, extra).await?))
    }

    /// PUBLISH; returns the number of subscribers that received it.
    pub async fn publish(&self, channel: &str, payload: &[u8]) -> Result<i64> {
        let mut c = redis::cmd("PUBLISH");
        c.arg(channel).arg(payload);
        match self.run(c, Duration::ZERO).await? {
            Resp::Int(n) => Ok(n),
            other => bail!("unexpected PUBLISH reply: {other:?}"),
        }
    }

    /// SUBSCRIBE / PSUBSCRIBE on a dedicated connection. Messages go into a bounded buffer of
    /// `buffer` messages; when it is full the reader stops reading the socket (backpressure).
    pub async fn subscribe(
        &self,
        channels: &[String],
        patterns: &[String],
        buffer: usize,
    ) -> Result<Subscription> {
        if channels.is_empty() && patterns.is_empty() {
            bail!("subscribe needs at least one channel or pattern");
        }
        let mut ps = tokio::time::timeout(self.cmd_timeout, self.client.get_async_pubsub())
            .await
            .map_err(|_| anyhow!("timed out opening the subscriber connection"))?
            .map_err(|e| anyhow!("{e}"))?;
        for ch in channels {
            ps.subscribe(ch.as_str())
                .await
                .map_err(|e| anyhow!("SUBSCRIBE {ch}: {e}"))?;
        }
        for p in patterns {
            ps.psubscribe(p.as_str())
                .await
                .map_err(|e| anyhow!("PSUBSCRIBE {p}: {e}"))?;
        }
        let (tx, rx) = mpsc::channel(buffer.max(1));
        let mut stream = ps.into_on_message();
        let task = tokio::spawn(async move {
            while let Some(m) = stream.next().await {
                let mut msg = Message::new(
                    m.get_channel_name().to_owned(),
                    Bytes::copy_from_slice(m.get_payload_bytes()),
                );
                if let Ok(Some(p)) = m.get_pattern::<Option<String>>() {
                    msg.headers.push(("pattern".into(), p));
                }
                if tx.send(msg).await.is_err() {
                    break;
                }
            }
        });
        Ok(Subscription { rx, task })
    }

    /// XADD. `id` defaults to `*`. Returns the new entry id.
    pub async fn xadd(
        &self,
        stream: &str,
        id: Option<&str>,
        fields: &[(String, Vec<u8>)],
        maxlen: Option<u64>,
    ) -> Result<String> {
        if fields.is_empty() {
            bail!("XADD needs at least one field");
        }
        let mut c = redis::cmd("XADD");
        c.arg(stream);
        if let Some(n) = maxlen {
            c.arg("MAXLEN").arg("~").arg(n);
        }
        c.arg(id.unwrap_or("*"));
        for (k, v) in fields {
            c.arg(k.as_str()).arg(v.as_slice());
        }
        match self.run(c, Duration::ZERO).await? {
            Resp::BulkString(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
            Resp::SimpleString(s) => Ok(s),
            other => bail!("unexpected XADD reply: {other:?}"),
        }
    }

    /// XREAD of `(stream, last_id)` pairs; use `$` only via [`Self::last_id`]. `block` waits
    /// server-side. Empty when nothing arrived.
    pub async fn xread(
        &self,
        streams: &[(String, String)],
        count: Option<usize>,
        block: Option<Duration>,
    ) -> Result<Vec<Message>> {
        let mut c = redis::cmd("XREAD");
        if let Some(n) = count {
            c.arg("COUNT").arg(n);
        }
        if let Some(b) = block {
            c.arg("BLOCK").arg(b.as_millis() as u64);
        }
        c.arg("STREAMS");
        for (s, _) in streams {
            c.arg(s.as_str());
        }
        for (_, id) in streams {
            c.arg(id.as_str());
        }
        let r = self.run(c, block.unwrap_or_default()).await?;
        Ok(parse_stream_reply(r))
    }

    /// XGROUP CREATE (with MKSTREAM). With `ignore_exists`, an existing group is not an error.
    pub async fn xgroup_create(
        &self,
        stream: &str,
        group: &str,
        start_id: &str,
        ignore_exists: bool,
    ) -> Result<()> {
        let mut c = redis::cmd("XGROUP");
        c.arg("CREATE")
            .arg(stream)
            .arg(group)
            .arg(start_id)
            .arg("MKSTREAM");
        match self.run(c, Duration::ZERO).await {
            Ok(_) => Ok(()),
            Err(e) if ignore_exists && e.to_string().contains("BUSYGROUP") => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// XREADGROUP for `consumer` in `group`; pass `>` as the id for new messages.
    pub async fn xreadgroup(
        &self,
        group: &str,
        consumer: &str,
        streams: &[(String, String)],
        count: Option<usize>,
        block: Option<Duration>,
    ) -> Result<Vec<Message>> {
        let mut c = redis::cmd("XREADGROUP");
        c.arg("GROUP").arg(group).arg(consumer);
        if let Some(n) = count {
            c.arg("COUNT").arg(n);
        }
        if let Some(b) = block {
            c.arg("BLOCK").arg(b.as_millis() as u64);
        }
        c.arg("STREAMS");
        for (s, _) in streams {
            c.arg(s.as_str());
        }
        for (_, id) in streams {
            c.arg(id.as_str());
        }
        let mut msgs = parse_stream_reply(self.run(c, block.unwrap_or_default()).await?);
        for m in &mut msgs {
            m.ack = m.id.clone();
        }
        Ok(msgs)
    }

    /// XACK; returns how many entries were acknowledged.
    pub async fn xack(&self, stream: &str, group: &str, ids: &[String]) -> Result<i64> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut c = redis::cmd("XACK");
        c.arg(stream).arg(group);
        for i in ids {
            c.arg(i.as_str());
        }
        match self.run(c, Duration::ZERO).await? {
            Resp::Int(n) => Ok(n),
            other => bail!("unexpected XACK reply: {other:?}"),
        }
    }

    /// The id of the newest entry in `stream` (`0-0` when empty): the "from now" position.
    pub async fn last_id(&self, stream: &str) -> Result<String> {
        let mut c = redis::cmd("XREVRANGE");
        c.arg(stream).arg("+").arg("-").arg("COUNT").arg(1);
        let v = resp_to_json(self.run(c, Duration::ZERO).await?);
        Ok(v[0][0].as_str().unwrap_or("0-0").to_owned())
    }

    /// A [`BatchReceive`] tailing `stream` from `after_id` (or from now when `None`). With
    /// `group = Some((group, consumer))` it reads through the group and acknowledges.
    pub async fn stream_reader(
        &self,
        stream: &str,
        after_id: Option<&str>,
        group: Option<(&str, &str)>,
    ) -> Result<StreamReader> {
        let last = match (group, after_id) {
            (Some(_), _) => "0".to_owned(),
            (None, Some(id)) => id.to_owned(),
            (None, None) => self.last_id(stream).await?,
        };
        Ok(StreamReader {
            client: self.clone(),
            stream: stream.to_owned(),
            last,
            group: group.map(|(g, c)| (g.to_owned(), c.to_owned())),
            ack: AckMode::All,
            pending: group.is_some(),
        })
    }
}

/// Seconds a blocking command will wait (`BLPOP k 5`, `XREAD BLOCK 2000 ...`), if any.
fn block_secs(args: &[String]) -> Option<f64> {
    let name = args.first()?.to_ascii_uppercase();
    match name.as_str() {
        "BLPOP" | "BRPOP" | "BRPOPLPUSH" | "BLMOVE" | "BZPOPMIN" | "BZPOPMAX" => {
            args.last()?.parse::<f64>().ok()
        }
        "XREAD" | "XREADGROUP" => {
            let i = args.iter().position(|a| a.eq_ignore_ascii_case("BLOCK"))?;
            args.get(i + 1)?.parse::<f64>().ok().map(|ms| ms / 1000.0)
        }
        _ => None,
    }
}

/// A live subscription: a bounded stream of messages. Dropping it closes the connection.
pub struct Subscription {
    rx: mpsc::Receiver<Message>,
    task: JoinHandle<()>,
}

impl Subscription {
    /// The next message; `None` when the connection closed.
    pub async fn recv(&mut self) -> Option<Message> {
        self.rx.recv().await
    }
}

impl MessageSource for Subscription {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move { Ok(self.rx.recv().await) })
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Tails one stream (optionally through a consumer group); see [`RedisClient::stream_reader`].
pub struct StreamReader {
    client: RedisClient,
    stream: String,
    last: String,
    group: Option<(String, String)>,
    ack: AckMode,
    /// Still reading this consumer's own pending entries (delivered earlier, never acked)
    /// before asking for new ones: a cancelled read must not lose what it had received.
    pending: bool,
}

/// What a group reader acknowledges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckMode {
    /// Every entry read, as soon as it is read.
    All,
    /// Only the entry a wait matched (see [`BatchReceive::settle`]); the rest stay pending.
    Matched,
    /// Nothing.
    Never,
}

impl StreamReader {
    /// Leave entries read through a group unacknowledged (they stay in the group's pending
    /// list for another consumer or a later `XACK`). No effect without a group.
    pub fn without_ack(mut self) -> Self {
        self.ack = AckMode::Never;
        self
    }

    /// Read only new entries (`>`): never replay this consumer's older pending entries. For
    /// test readers, whose group is their own and whose backlog is not today's evidence.
    pub fn new_only(mut self) -> Self {
        self.pending = false;
        self
    }

    /// Acknowledge only the entry a wait matches; entries skipped stay pending.
    pub fn ack_matched(mut self) -> Self {
        self.ack = AckMode::Matched;
        self
    }
}

impl BatchReceive for StreamReader {
    fn receive_batch(&mut self, wait: Duration) -> BoxFuture<'_, Result<Vec<Message>>> {
        Box::pin(async move {
            let block = Some(wait.max(Duration::from_millis(1)));
            let msgs = match self.group.clone() {
                Some((g, c)) => {
                    // Pending entries first (id `0`, then after the last one seen); only when
                    // there are none, new entries (`>`).
                    let id = if self.pending {
                        self.last.as_str()
                    } else {
                        ">"
                    };
                    let streams = [(self.stream.clone(), id.to_owned())];
                    let mut m = self
                        .client
                        .xreadgroup(&g, &c, &streams, Some(100), block)
                        .await?;
                    if self.pending {
                        match m.last().and_then(|m| m.id.clone()) {
                            Some(last) => self.last = last,
                            None => {
                                self.pending = false;
                                m = self
                                    .client
                                    .xreadgroup(
                                        &g,
                                        &c,
                                        &[(self.stream.clone(), ">".to_owned())],
                                        Some(100),
                                        block,
                                    )
                                    .await?;
                            }
                        }
                    }
                    if self.ack == AckMode::All {
                        let ids: Vec<String> = m.iter().filter_map(|m| m.id.clone()).collect();
                        self.client.xack(&self.stream, &g, &ids).await?;
                    }
                    m
                }
                None => {
                    let streams = [(self.stream.clone(), self.last.clone())];
                    let m = self.client.xread(&streams, Some(100), block).await?;
                    if let Some(id) = m.last().and_then(|m| m.id.clone()) {
                        self.last = id;
                    }
                    m
                }
            };
            Ok(msgs)
        })
    }

    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        let target = match (&self.group, self.ack, matched.and_then(|m| m.id.clone())) {
            (Some((g, _)), AckMode::Matched, Some(id)) => Some((g.clone(), id)),
            _ => None,
        };
        Box::pin(async move {
            if let Some((g, id)) = target {
                self.client.xack(&self.stream, &g, &[id]).await?;
            }
            Ok(())
        })
    }
}

/// Fails with [`rigel_model::hosts::UnresolvableHost`] when a Sentinel announced a master
/// name that neither the aliases nor this computer's resolver knows.
async fn ensure_resolvable(cfg: &RedisConfig, host: &str, port: u16) -> Result<()> {
    if host.parse::<std::net::IpAddr>().is_ok() || cfg.aliases.lookup(host).is_some() {
        return Ok(());
    }
    let found = match tokio::net::lookup_host((host, port)).await {
        Ok(mut a) => a.next().is_some(),
        Err(_) => false,
    };
    match found {
        true => Ok(()),
        false => Err(anyhow::Error::new(
            rigel_model::hosts::UnresolvableHost::new(
                host,
                Some(&port.to_string()),
                "cluster node",
            ),
        )),
    }
}

async fn resolve_master(cfg: &RedisConfig, s: &SentinelConfig) -> Result<(String, u16)> {
    let mut last_err = anyhow!("no sentinel addresses configured");
    for addr in &s.addrs {
        let mut u =
            url::Url::parse(&format!("redis://{addr}")).context("invalid sentinel address")?;
        if let Some(p) = &s.password {
            let _ = u.set_password(Some(p));
        }
        let attempt = async {
            let client = redis::Client::open(u.as_str())?;
            let mut conn = client
                .get_multiplexed_async_connection_with_config(
                    &AsyncConnectionConfig::new()
                        .set_connection_timeout(Some(cfg.connect_timeout))
                        .set_response_timeout(Some(cfg.command_timeout)),
                )
                .await?;
            let r: Vec<String> = redis::cmd("SENTINEL")
                .arg("get-master-addr-by-name")
                .arg(&s.master)
                .query_async(&mut conn)
                .await?;
            Ok::<_, redis::RedisError>(r)
        };
        match attempt.await {
            Ok(r) if r.len() == 2 => {
                let port = r[1]
                    .parse::<u16>()
                    .context("sentinel returned a bad port")?;
                return Ok((r[0].clone(), port));
            }
            Ok(_) => last_err = anyhow!("sentinel {addr} does not know master `{}`", s.master),
            Err(e) => last_err = anyhow!("sentinel {addr}: {e}"),
        }
    }
    Err(last_err.context("resolving the Redis master through Sentinel"))
}

fn text_or_b64(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(_) => format!("base64:{}", crate::b64(b)),
    }
}

/// Convert a RESP value to JSON.
pub fn resp_to_json(v: Resp) -> Value {
    match v {
        Resp::Nil => Value::Null,
        Resp::Int(n) => n.into(),
        Resp::BulkString(b) => text_or_b64(&b).into(),
        Resp::SimpleString(s) => s.into(),
        Resp::Okay => "OK".into(),
        Resp::Array(a) | Resp::Set(a) => a.into_iter().map(resp_to_json).collect(),
        Resp::Map(m) => {
            let stringy = m
                .iter()
                .all(|(k, _)| matches!(k, Resp::BulkString(_) | Resp::SimpleString(_)));
            if stringy {
                let mut o = Map::new();
                for (k, v) in m {
                    let key = match resp_to_json(k) {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    o.insert(key, resp_to_json(v));
                }
                Value::Object(o)
            } else {
                m.into_iter()
                    .map(|(k, v)| Value::Array(vec![resp_to_json(k), resp_to_json(v)]))
                    .collect()
            }
        }
        Resp::Attribute { data, .. } => resp_to_json(*data),
        Resp::Double(d) => serde_json::Number::from_f64(d).map_or(Value::Null, Value::Number),
        Resp::Boolean(b) => b.into(),
        Resp::VerbatimString { text, .. } => text.into(),
        Resp::BigNumber(n) => String::from_utf8_lossy(&n).into_owned().into(),
        Resp::Push { .. } => Value::Null,
        Resp::ServerError(e) => format!("{e:?}").into(),
        #[allow(unreachable_patterns)]
        _ => Value::Null,
    }
}

/// Parse an XREAD / XREADGROUP reply (RESP2 array-of-arrays or RESP3 map) into messages.
/// The body of each message is a JSON object of the entry's fields.
fn parse_stream_reply(v: Resp) -> Vec<Message> {
    let per_stream: Vec<(Resp, Resp)> = match v {
        Resp::Map(m) => m,
        Resp::Array(a) => a
            .into_iter()
            .filter_map(|s| match s {
                Resp::Array(mut p) if p.len() == 2 => {
                    let entries = p.pop()?;
                    Some((p.pop()?, entries))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for (name, entries) in per_stream {
        let Value::String(stream) = resp_to_json(name) else {
            continue;
        };
        let Resp::Array(entries) = entries else {
            continue;
        };
        for e in entries {
            let Resp::Array(mut pair) = e else { continue };
            if pair.len() != 2 {
                continue;
            }
            let fields = pair.pop().unwrap_or(Resp::Nil);
            let id = match pair.pop() {
                Some(Resp::BulkString(b)) => String::from_utf8_lossy(&b).into_owned(),
                Some(Resp::SimpleString(s)) => s,
                _ => continue,
            };
            let mut obj = Map::new();
            match fields {
                Resp::Array(f) => {
                    let mut it = f.into_iter();
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        if let Value::String(k) = resp_to_json(k) {
                            obj.insert(k, resp_to_json(v));
                        }
                    }
                }
                Resp::Map(f) => {
                    for (k, v) in f {
                        if let Value::String(k) = resp_to_json(k) {
                            obj.insert(k, resp_to_json(v));
                        }
                    }
                }
                _ => {}
            }
            let mut m = Message::new(stream.clone(), Bytes::from(Value::Object(obj).to_string()));
            m.id = Some(id);
            out.push(m);
        }
    }
    out
}

#[cfg(test)]
mod tests {

    /// RIGEL-AUDIT-099 review: a `rediss://` URL ending in `#insecure` skips certificate
    /// checks in redis-rs, so it counts as insecure; nothing else in a URL does.
    #[test]
    fn rediss_insecure_fragment_counts_as_skipping_checks() {
        assert!(url_skips_tls_verification("rediss://h:6380/#insecure"));
        assert!(url_skips_tls_verification(" REDISS://h/0#insecure"));
        assert!(!url_skips_tls_verification("rediss://h:6380/"));
        assert!(!url_skips_tls_verification("redis://h/#insecure"));
        assert!(!url_skips_tls_verification("rediss://h/#other"));
        // The URL parser drops tabs and line breaks, as redis-rs sees them.
        assert!(url_skips_tls_verification("rediss://h:6380/#in\tsecure"));
        assert!(url_skips_tls_verification("re\ndiss://h/#insecure"));
        let c = RedisConfig {
            url: "rediss://h/".into(),
            insecure: true,
            ..Default::default()
        };
        assert!(c.skips_tls_verification());
    }

    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    type Entry = (String, Vec<(String, String)>);

    /// What the fake server records and serves.
    #[derive(Default)]
    struct Fake {
        commands: Mutex<Vec<Vec<String>>>,
        kv: Mutex<HashMap<String, String>>,
        stream: Mutex<Vec<Entry>>,
    }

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

    fn arr(items: &[String]) -> String {
        format!("*{}\r\n{}", items.len(), items.concat())
    }

    /// A minimal RESP2 server: enough of Redis for these tests.
    async fn serve(fake: Arc<Fake>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                let fake = fake.clone();
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    while let Some(cmd) = read_cmd(&mut r).await {
                        fake.commands.lock().unwrap().push(cmd.clone());
                        let name = cmd[0].to_ascii_uppercase();
                        let reply = match name.as_str() {
                            "SUBSCRIBE" | "PSUBSCRIBE" => {
                                let kind = name.to_ascii_lowercase();
                                let ack = format!("*3\r\n{}{}:1\r\n", bulk(&kind), bulk(&cmd[1]));
                                w.write_all(ack.as_bytes()).await.unwrap();
                                if name == "SUBSCRIBE" {
                                    let m = format!(
                                        "*3\r\n{}{}{}",
                                        bulk("message"),
                                        bulk(&cmd[1]),
                                        bulk("hello")
                                    );
                                    w.write_all(m.as_bytes()).await.unwrap();
                                } else {
                                    let m = format!(
                                        "*4\r\n{}{}{}{}",
                                        bulk("pmessage"),
                                        bulk(&cmd[1]),
                                        bulk("news.sport"),
                                        bulk("goal")
                                    );
                                    w.write_all(m.as_bytes()).await.unwrap();
                                }
                                continue;
                            }
                            "PUBLISH" => ":2\r\n".to_owned(),
                            "GET" => match fake.kv.lock().unwrap().get(&cmd[1]) {
                                Some(v) => bulk(v),
                                None => "$-1\r\n".into(),
                            },
                            "HGETALL" => arr(&[bulk("a"), bulk("1"), bulk("b"), bulk("2")]),
                            "TTL" => ":-1\r\n".into(),
                            "XADD" => {
                                let rest = &cmd[2..];
                                let rest = if rest[0] == "MAXLEN" {
                                    &rest[3..]
                                } else {
                                    rest
                                };
                                let mut s = fake.stream.lock().unwrap();
                                let id = format!("{}-0", s.len() + 1);
                                let fields = rest[1..]
                                    .chunks(2)
                                    .map(|c| (c[0].clone(), c[1].clone()))
                                    .collect();
                                s.push((id.clone(), fields));
                                bulk(&id)
                            }
                            "XREVRANGE" => {
                                let s = fake.stream.lock().unwrap();
                                match s.last() {
                                    Some((id, _)) => arr(&[arr(&[bulk(id), arr(&[])])]),
                                    None => "*0\r\n".into(),
                                }
                            }
                            "XREAD" | "XREADGROUP" => {
                                let after = cmd.last().unwrap().clone();
                                let s = fake.stream.lock().unwrap();
                                let entries: Vec<String> = s
                                    .iter()
                                    .filter(|(id, _)| after == ">" || id.as_str() > after.as_str())
                                    .map(|(id, f)| {
                                        let flat: Vec<String> = f
                                            .iter()
                                            .flat_map(|(k, v)| [bulk(k), bulk(v)])
                                            .collect();
                                        arr(&[bulk(id), arr(&flat)])
                                    })
                                    .collect();
                                if entries.is_empty() {
                                    "*-1\r\n".into()
                                } else {
                                    arr(&[arr(&[bulk("orders"), arr(&entries)])])
                                }
                            }
                            "XACK" => format!(":{}\r\n", cmd.len() - 3),
                            "XGROUP" => "-BUSYGROUP Consumer Group name already exists\r\n".into(),
                            "BOOM" => "-ERR unknown command 'BOOM'\r\n".into(),
                            // AUTH, SELECT, CLIENT SETINFO, HELLO ...
                            _ => "+OK\r\n".into(),
                        };
                        w.write_all(reply.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        format!("redis://{addr}")
    }

    async fn connect(fake: &Arc<Fake>, cfg: impl FnOnce(&mut RedisConfig)) -> RedisClient {
        let mut c = RedisConfig {
            url: serve(fake.clone()).await,
            ..Default::default()
        };
        cfg(&mut c);
        RedisClient::connect(&c).await.unwrap()
    }

    #[tokio::test]
    async fn auth_acl_user_and_db_are_sent() {
        let fake = Arc::new(Fake::default());
        let _c = connect(&fake, |c| {
            c.username = Some("app".into());
            c.password = Some("p@ss w0rd".into());
            c.db = Some(3);
        })
        .await;
        let cmds = fake.commands.lock().unwrap().clone();
        let auth = cmds
            .iter()
            .find(|c| c[0].eq_ignore_ascii_case("AUTH"))
            .expect("AUTH sent");
        assert_eq!(&auth[1..], ["app", "p@ss w0rd"]);
        let sel = cmds
            .iter()
            .find(|c| c[0].eq_ignore_ascii_case("SELECT"))
            .expect("SELECT sent");
        assert_eq!(sel[1], "3");
    }

    #[tokio::test]
    async fn generic_commands_return_json() {
        let fake = Arc::new(Fake::default());
        fake.kv.lock().unwrap().insert("k".into(), "v".into());
        let c = connect(&fake, |_| {}).await;
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            c.command(&s(&["GET", "k"])).await.unwrap(),
            Value::from("v")
        );
        assert_eq!(
            c.command(&s(&["GET", "missing"])).await.unwrap(),
            Value::Null
        );
        assert_eq!(c.command(&s(&["TTL", "k"])).await.unwrap(), Value::from(-1));
        // RESP2 HGETALL is a flat array.
        assert_eq!(
            c.command(&s(&["HGETALL", "h"])).await.unwrap(),
            serde_json::json!(["a", "1", "b", "2"])
        );
        let e = c.command(&s(&["BOOM"])).await.unwrap_err().to_string();
        assert!(e.contains("unknown command"), "{e}");
        assert!(c.command(&[]).await.is_err());
    }

    #[tokio::test]
    async fn publish_returns_receiver_count() {
        let fake = Arc::new(Fake::default());
        let c = connect(&fake, |_| {}).await;
        assert_eq!(c.publish("ch", b"x").await.unwrap(), 2);
    }

    #[tokio::test]
    async fn subscribe_and_psubscribe_deliver_messages() {
        let fake = Arc::new(Fake::default());
        let c = connect(&fake, |_| {}).await;
        let mut sub = c.subscribe(&["news".into()], &[], 8).await.unwrap();
        let m = crate::wait_for_message(
            &mut sub,
            &crate::MessageFilter {
                body_contains: Some("hell".into()),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!((m.source.as_str(), m.text().as_ref()), ("news", "hello"));

        let mut psub = c.subscribe(&[], &["news.*".into()], 8).await.unwrap();
        let m = psub.recv().await.unwrap();
        assert_eq!(m.source, "news.sport");
        assert_eq!(m.header("pattern"), Some("news.*"));
        assert!(c.subscribe(&[], &[], 8).await.is_err());
    }

    #[tokio::test]
    async fn streams_xadd_xread_group_and_ack() {
        let fake = Arc::new(Fake::default());
        let c = connect(&fake, |_| {}).await;
        let id = c
            .xadd(
                "orders",
                None,
                &[
                    ("sku".into(), b"A1".to_vec()),
                    ("qty".into(), b"2".to_vec()),
                ],
                Some(1000),
            )
            .await
            .unwrap();
        assert_eq!(id, "1-0");
        let added = fake
            .commands
            .lock()
            .unwrap()
            .iter()
            .find(|c| c[0] == "XADD")
            .unwrap()
            .clone();
        assert_eq!(added[2..5], ["MAXLEN", "~", "1000"]);

        let msgs = c
            .xread(&[("orders".into(), "0-0".into())], Some(10), None)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id.as_deref(), Some("1-0"));
        assert_eq!(msgs[0].source, "orders");
        let body: Value = serde_json::from_slice(&msgs[0].body).unwrap();
        assert_eq!(body, serde_json::json!({"sku": "A1", "qty": "2"}));
        assert!(
            c.xread(
                &[("orders".into(), "1-0".into())],
                None,
                Some(Duration::from_millis(10))
            )
            .await
            .unwrap()
            .is_empty()
        );

        c.xgroup_create("orders", "g", "$", true).await.unwrap();
        assert!(c.xgroup_create("orders", "g", "$", false).await.is_err());
        let g = c
            .xreadgroup("g", "c1", &[("orders".into(), ">".into())], None, None)
            .await
            .unwrap();
        assert_eq!(g[0].ack.as_deref(), Some("1-0"));
        assert_eq!(c.xack("orders", "g", &["1-0".into()]).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn stream_reader_tails_from_now() {
        let fake = Arc::new(Fake::default());
        let c = connect(&fake, |_| {}).await;
        c.xadd("orders", None, &[("old".into(), b"1".to_vec())], None)
            .await
            .unwrap();
        let reader = c.stream_reader("orders", None, None).await.unwrap();
        c.xadd("orders", None, &[("new".into(), b"1".to_vec())], None)
            .await
            .unwrap();
        let mut src = crate::BatchSource::new(reader, Duration::from_millis(50));
        let m = crate::wait_for_message(
            &mut src,
            &crate::MessageFilter {
                json_path: Some(("$.new".into(), Value::from("1"))),
                ..Default::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(m.id.as_deref(), Some("2-0"));
    }

    #[tokio::test]
    async fn group_readers_for_tests_read_only_new_entries_but_the_cli_reads_pending_first() {
        let fake = Arc::new(Fake::default());
        let c = connect(&fake, |_| {}).await;
        c.xadd("orders", None, &[("a".into(), b"1".to_vec())], None)
            .await
            .unwrap();
        let ids = |fake: &Fake| -> Vec<String> {
            fake.commands
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c[0].eq_ignore_ascii_case("XREADGROUP"))
                .map(|c| c.last().unwrap().clone())
                .collect()
        };
        let mut hub = c
            .stream_reader("orders", None, Some(("g", "c")))
            .await
            .unwrap()
            .new_only();
        hub.receive_batch(Duration::from_millis(10)).await.unwrap();
        assert_eq!(ids(&fake), vec![">"], "a hub reader never asks for pending");
        let mut cli = c
            .stream_reader("orders", None, Some(("g", "c")))
            .await
            .unwrap();
        cli.receive_batch(Duration::from_millis(10)).await.unwrap();
        assert_eq!(
            ids(&fake)[1],
            "0",
            "the CLI reads its pending entries first"
        );
    }

    #[test]
    fn config_debug_and_url_redaction() {
        let c = RedisConfig {
            url: "redis://u:topsecret@h:6379/0".into(),
            password: Some("pw-secret".into()),
            ..Default::default()
        };
        let d = format!("{c:?}");
        assert!(!d.contains("topsecret") && !d.contains("pw-secret"), "{d}");
        let u = c.effective_url(Some(("10.0.0.5", 7000))).unwrap();
        assert_eq!(
            (u.host_str(), u.port(), u.password()),
            (Some("10.0.0.5"), Some(7000), Some("pw-secret"))
        );
        assert!(
            RedisConfig {
                url: "http://x".into(),
                ..Default::default()
            }
            .effective_url(None)
            .is_err()
        );
    }

    #[test]
    fn resp_conversion_handles_binary_and_maps() {
        assert_eq!(
            resp_to_json(Resp::BulkString(vec![0xff, 0x00])),
            Value::from("base64:/wA=")
        );
        let m = resp_to_json(Resp::Map(vec![(
            Resp::SimpleString("a".into()),
            Resp::Int(1),
        )]));
        assert_eq!(m, serde_json::json!({"a": 1}));
        assert_eq!(
            block_secs(&["BLPOP".into(), "k".into(), "5".into()]),
            Some(5.0)
        );
        assert_eq!(
            block_secs(&["XREAD".into(), "BLOCK".into(), "2000".into()]),
            Some(2.0)
        );
        assert_eq!(block_secs(&["GET".into(), "k".into()]), None);
    }

    #[tokio::test]
    async fn rediss_trusts_only_the_configured_ca() {
        use std::sync::Arc as A;
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let cert = ck.cert.der().clone();
        let key =
            rustls::pki_types::PrivateKeyDer::try_from(ck.signing_key.serialize_der()).unwrap();
        install_crypto();
        let cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(A::new(cfg));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(sock).await else {
                        return;
                    };
                    let (r, mut w) = tokio::io::split(tls);
                    let mut r = BufReader::new(r);
                    while read_cmd(&mut r).await.is_some() {
                        let _ = w.write_all(b"+OK\r\n").await;
                    }
                });
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, ck.cert.pem()).unwrap();
        let mut cfg = RedisConfig {
            url: format!("rediss://localhost:{port}"),
            ca_file: Some(ca),
            connect_timeout: Duration::from_secs(3),
            ..Default::default()
        };
        let c = RedisClient::connect(&cfg).await.unwrap();
        assert_eq!(
            c.command(&["PING".into()]).await.unwrap(),
            Value::from("OK")
        );
        // Without the CA the self-signed certificate is rejected.
        cfg.ca_file = None;
        assert!(RedisClient::connect(&cfg).await.is_err());
    }

    #[tokio::test]
    async fn sentinel_resolves_the_master() {
        let master = Arc::new(Fake::default());
        master
            .kv
            .lock()
            .unwrap()
            .insert("who".into(), "master".into());
        let maddr = serve(master).await;
        let mport: u16 = maddr.rsplit(':').next().unwrap().parse().unwrap();
        // A sentinel that answers SENTINEL get-master-addr-by-name.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let saddr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    while let Some(cmd) = read_cmd(&mut r).await {
                        let reply = if cmd[0].eq_ignore_ascii_case("SENTINEL") {
                            arr(&[bulk("127.0.0.1"), bulk(&mport.to_string())])
                        } else {
                            "+OK\r\n".into()
                        };
                        w.write_all(reply.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        let c = RedisClient::connect(&RedisConfig {
            url: "redis://ignored:1".into(),
            sentinel: Some(SentinelConfig {
                addrs: vec![saddr.to_string()],
                master: "mymaster".into(),
                password: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(
            c.command(&["GET".into(), "who".into()]).await.unwrap(),
            Value::from("master")
        );
    }
}
