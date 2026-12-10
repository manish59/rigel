//! Messaging view-model: sources, per-source field meaning, form to engine
//! config mapping and the Redis command guard. Pure logic, unit tested.

use rigel_messaging::PayloadFormat;
use rigel_messaging::model::{AmqpRequest, MqttRequest, NatsAuthSpec, NatsRequest};
use rigel_queues::redis_client::RedisConfig;
use std::path::PathBuf;

use crate::panels::protocols::model::{parse_num, parse_pairs};

/// The messaging systems of the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// Redis pub/sub and commands.
    Redis,
    /// MQTT.
    Mqtt,
    /// AMQP 0-9-1 (RabbitMQ).
    Amqp,
    /// NATS.
    Nats,
    /// AWS SQS.
    Sqs,
    /// AWS SNS (publish only).
    Sns,
    /// Google Pub/Sub.
    PubSub,
    /// Azure Service Bus.
    ServiceBus,
    /// Apache Kafka (a `kafka:topic` message item).
    Kafka,
}

impl Source {
    /// All sources in display order.
    pub const ALL: [Source; 9] = [
        Source::Redis,
        Source::Mqtt,
        Source::Amqp,
        Source::Nats,
        Source::Sqs,
        Source::Sns,
        Source::PubSub,
        Source::ServiceBus,
        Source::Kafka,
    ];

    /// Button caption.
    pub fn name(self) -> &'static str {
        match self {
            Source::Redis => "Redis",
            Source::Mqtt => "MQTT",
            Source::Amqp => "AMQP",
            Source::Nats => "NATS",
            Source::Sqs => "SQS",
            Source::Sns => "SNS",
            Source::PubSub => "Pub/Sub",
            Source::ServiceBus => "Service Bus",
            Source::Kafka => "Kafka",
        }
    }

    /// Whether the source can be subscribed to.
    pub fn can_subscribe(self) -> bool {
        self != Source::Sns
    }

    /// Cloud queues with no true peek (SQS, Pub/Sub, Service Bus): every read hides the
    /// message from the app and raises its receive count, so the view never watches them.
    /// It reads N messages on request and releases them at once (ADR 0024).
    pub fn receives_on_demand(self) -> bool {
        matches!(self, Source::Sqs | Source::PubSub | Source::ServiceBus)
    }

    /// Name of the read sub-tab: "Receive" for cloud queues, else "Wait / Subscribe".
    pub fn read_tab_name(self) -> &'static str {
        if self.receives_on_demand() {
            "Receive"
        } else {
            "Wait / Subscribe"
        }
    }

    /// Caption of the field a cloud queue "Receive" reads from.
    pub fn receive_caption(self) -> &'static str {
        match self {
            Source::Sqs => "Queue URL",
            Source::PubSub => "Subscription",
            _ => "Queue or subscription",
        }
    }

    /// The one-line warning shown before a cloud queue receive.
    pub fn receive_warning(self) -> &'static str {
        match self {
            Source::Sqs => {
                "Receiving raises each message's receive count and can push it toward the dead-letter queue. Messages are released at once (visibility 0), never deleted."
            }
            Source::PubSub => {
                "Receiving counts as a delivery attempt and can push messages toward the dead-letter topic. Messages are released at once (ack deadline 0), never acknowledged."
            }
            Source::ServiceBus => {
                "Receiving raises each message's delivery count and can push it to the dead-letter queue. Messages are abandoned at once, never completed."
            }
            _ => "",
        }
    }

    /// What the generic connection fields mean for this source.
    pub fn labels(self) -> Labels {
        let l = |addr, user, secret, extra, target, sub| Labels {
            addr,
            user,
            secret,
            extra,
            target,
            sub,
        };
        match self {
            Source::Redis => l(
                "redis://127.0.0.1:6379 (rediss:// for TLS)",
                "ACL user",
                "Password",
                "Database index",
                "Channel",
                "Channels, patterns as p:news.*",
            ),
            Source::Mqtt => l(
                "host:1883",
                "Username",
                "Password",
                "Client id",
                "Topic",
                "Topic filter, + and # allowed",
            ),
            Source::Amqp => l(
                "host:5672",
                "Username",
                "Password",
                "Virtual host (/)",
                "exchange:routing-key (empty exchange = queue)",
                "Queue",
            ),
            Source::Nats => l(
                "127.0.0.1:4222, comma separated",
                "Username (or token with no user)",
                "Password / token",
                "Credentials file (.creds)",
                "Subject",
                "Subject, * and > allowed",
            ),
            Source::Sqs => l(
                "Endpoint override (LocalStack)",
                "AWS profile",
                "",
                "Region",
                "Queue URL",
                "Queue URL",
            ),
            Source::Sns => l(
                "Endpoint override (LocalStack)",
                "AWS profile",
                "",
                "Region",
                "Topic ARN",
                "",
            ),
            Source::PubSub => l(
                "Endpoint override (emulator host:port)",
                "Credentials file",
                "Access token",
                "Project id",
                "Topic",
                "Subscription",
            ),
            Source::ServiceBus => l(
                "Endpoint override (emulator)",
                "",
                "Connection string",
                "",
                "Queue or topic",
                "Queue or topic/subscriptions/name",
            ),
            Source::Kafka => l(
                "host:9092, comma separated",
                "SASL user",
                "SASL password",
                "",
                "Topic",
                "Topic",
            ),
        }
    }
}

/// Captions and placeholders of the connection fields; empty means unused.
#[derive(Clone, Copy, Debug)]
pub struct Labels {
    /// Address field.
    pub addr: &'static str,
    /// User field.
    pub user: &'static str,
    /// Secret field.
    pub secret: &'static str,
    /// Extra field.
    pub extra: &'static str,
    /// Publish target.
    pub target: &'static str,
    /// Subscribe target.
    pub sub: &'static str,
}

/// Everything typed in the window.
#[derive(Clone, Debug)]
pub struct Form {
    /// Source.
    pub source: Source,
    /// Address / servers / endpoint.
    pub addr: String,
    /// User or profile.
    pub user: String,
    /// Password, token or connection string.
    pub secret: String,
    /// Extra field (see [`Source::labels`]).
    pub extra: String,
    /// TLS on.
    pub tls: bool,
    /// Skip certificate verification.
    pub insecure: bool,
    /// Publish target.
    pub target: String,
    /// Subscribe target.
    pub sub: String,
    /// Payload text.
    pub payload: String,
    /// Payload format.
    pub format: PayloadFormat,
    /// `name: value` lines.
    pub headers: String,
    /// MQTT QoS 0, 1 or 2.
    pub qos: u8,
    /// AMQP: declare the watched queue when the broker says it is missing (the
    /// connection's opt-in `declare = true`; off by default).
    pub declare: bool,
    /// Kafka: the whole resolved connection file (SASL mechanism, TLS, registry), kept so
    /// a saved connection's settings reach the client, not only the fields above.
    pub kafka: Option<toml::Table>,
    /// The project is trusted (a Kafka token command may run).
    pub trusted: bool,
}

impl Form {
    /// An empty form for `source`.
    pub fn new(source: Source) -> Self {
        Form {
            source,
            addr: String::new(),
            user: String::new(),
            secret: String::new(),
            extra: String::new(),
            tls: false,
            insecure: false,
            target: String::new(),
            sub: String::new(),
            payload: String::new(),
            format: PayloadFormat::Text,
            qos: 0,
            headers: String::new(),
            declare: false,
            kafka: None,
            trusted: false,
        }
    }

    /// Apply `f` (variable substitution) to every text field.
    pub fn resolve(&mut self, f: &dyn Fn(&str) -> String) {
        for s in [
            &mut self.addr,
            &mut self.user,
            &mut self.secret,
            &mut self.extra,
            &mut self.target,
            &mut self.sub,
            &mut self.payload,
            &mut self.headers,
        ] {
            *s = f(s);
        }
    }

    /// Values to mask in logs.
    pub fn secrets(&self) -> Vec<String> {
        let mut v = vec![self.secret.clone()];
        if self.source == Source::Redis
            && let Some(p) = url_password(&self.addr)
        {
            v.push(p);
        }
        v.retain(|s| s.len() >= 4);
        v
    }

    /// Header pairs (validated).
    pub fn pairs(&self) -> Result<Vec<(String, String)>, String> {
        parse_pairs(&self.headers)
    }

    fn host_port(&self, default: u16) -> Result<(String, u16), String> {
        let a = self.addr.trim();
        let a = a.split_once("://").map_or(a, |(_, r)| r);
        if a.is_empty() {
            return Ok(("localhost".into(), default));
        }
        match a.rsplit_once(':') {
            Some((h, p)) if !h.contains(']') || p.chars().all(|c| c.is_ascii_digit()) => {
                Ok((h.to_owned(), parse_num::<u16>(p, "Port")?))
            }
            _ => Ok((a.to_owned(), default)),
        }
    }

    fn tls(&self) -> rigel_messaging::TlsOptions {
        rigel_messaging::TlsOptions {
            enabled: self.tls || self.insecure,
            insecure: self.insecure,
            ..Default::default()
        }
    }

    fn opt(s: &str) -> Option<String> {
        Some(s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    /// The Kafka client settings: the saved connection when one was applied, else the
    /// brokers typed in the item (PLAIN SASL when a user is set).
    pub fn kafka_profile(&self) -> Result<rigel_stream::config::KafkaProfile, String> {
        if let Some(t) = &self.kafka {
            return rigel_stream::config::KafkaProfile::from_table(t).map_err(|e| format!("{e:#}"));
        }
        let brokers = self.addr.trim();
        if brokers.is_empty() {
            return Err(
                "Enter bootstrap servers, e.g. localhost:9092, or pick a connection".into(),
            );
        }
        let user = self.user.trim();
        let sasl = (!user.is_empty()).then(|| rigel_stream::config::SaslConfig {
            mechanism: Some(rigel_stream::config::SaslMechanism::Plain),
            username: Some(user.to_owned()),
            password: Some(self.secret.clone()),
            ..Default::default()
        });
        let tls = (self.tls || self.insecure).then(|| rigel_stream::config::TlsConfig {
            enabled: true,
            insecure_skip_verify: self.insecure,
            ..Default::default()
        });
        Ok(rigel_stream::config::KafkaProfile {
            brokers: brokers.to_owned(),
            client_id: Some("rigel-desktop".to_owned()),
            sasl,
            tls,
            ..Default::default()
        })
    }

    /// Redis settings.
    pub fn redis_config(&self) -> Result<RedisConfig, String> {
        let mut url = self.addr.trim().to_owned();
        if url.is_empty() {
            url = "redis://127.0.0.1:6379".into();
        } else if !url.contains("://") {
            url = format!("redis://{url}");
        }
        if self.tls && url.starts_with("redis://") {
            url = url.replacen("redis://", "rediss://", 1);
        }
        let db = match self.extra.trim() {
            "" => None,
            d => Some(parse_num::<i64>(d, "Database")?),
        };
        Ok(RedisConfig {
            url,
            username: Self::opt(&self.user),
            password: Some(self.secret.clone()).filter(|s| !s.is_empty()),
            db,
            insecure: self.insecure,
            ..Default::default()
        })
    }

    /// MQTT request for publishing or subscribing.
    pub fn mqtt_request(&self) -> Result<MqttRequest, String> {
        let (host, port) = self.host_port(1883)?;
        let mut r = MqttRequest::new("desktop", host);
        r.port = port;
        r.client_id = Self::opt(&self.extra);
        r.username = Self::opt(&self.user);
        r.password = Some(self.secret.clone()).filter(|s| !s.is_empty());
        r.tls = self.tls();
        r.qos = self.qos.min(2);
        r.format = self.format;
        Ok(r)
    }

    /// AMQP request for publishing or consuming.
    pub fn amqp_request(&self) -> Result<AmqpRequest, String> {
        let (host, port) = self.host_port(5672)?;
        let mut r = AmqpRequest::new("desktop", host);
        r.port = port;
        if let Some(v) = Self::opt(&self.extra) {
            r.vhost = v;
        }
        r.username = Self::opt(&self.user);
        r.password = Some(self.secret.clone()).filter(|s| !s.is_empty());
        r.tls = self.tls();
        r.format = self.format;
        let (ex, key) = self.target.split_once(':').unwrap_or(("", &self.target));
        r.exchange = ex.trim().to_owned();
        r.routing_key = key.trim().to_owned();
        r.queue = self.sub.trim().to_owned();
        Ok(r)
    }

    /// NATS request for publishing or subscribing.
    pub fn nats_request(&self) -> Result<NatsRequest, String> {
        let servers: Vec<String> = self
            .addr
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let servers = if servers.is_empty() {
            vec!["127.0.0.1:4222".to_owned()]
        } else {
            servers
        };
        let mut r = NatsRequest::new("desktop", servers);
        r.auth = if let Some(f) = Self::opt(&self.extra) {
            NatsAuthSpec::Creds {
                file: PathBuf::from(f),
            }
        } else if let Some(u) = Self::opt(&self.user) {
            NatsAuthSpec::UserPass {
                user: u,
                password: self.secret.clone(),
            }
        } else if !self.secret.is_empty() {
            NatsAuthSpec::Token {
                token: self.secret.clone(),
            }
        } else {
            NatsAuthSpec::None
        };
        r.tls = self.tls();
        r.format = self.format;
        r.subject = self.target.trim().to_owned();
        Ok(r)
    }

    /// Redis channels and patterns from the subscribe field (`p:` marks a pattern).
    pub fn redis_subscriptions(&self) -> (Vec<String>, Vec<String>) {
        let mut channels = Vec::new();
        let mut patterns = Vec::new();
        for t in self.sub.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            match t.strip_prefix("p:") {
                Some(p) => patterns.push(p.to_owned()),
                None => channels.push(t.to_owned()),
            }
        }
        (channels, patterns)
    }
}

impl Form {
    /// Fill the connection fields from a saved connection whose `{{variables}}` and named
    /// secrets are already filled in (see `connections::resolve`).
    pub fn apply_connection(&mut self, t: &toml::Table) -> Result<(), String> {
        let s = |k: &str| {
            t.get(k)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_default()
        };
        let port = |default: i64| {
            t.get("port")
                .and_then(toml::Value::as_integer)
                .unwrap_or(default)
        };
        self.tls = t.get("tls").and_then(toml::Value::as_bool).unwrap_or(false);
        self.declare = t
            .get("declare")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        self.insecure = t
            .get("insecure")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        match self.source {
            Source::Redis => {
                self.addr = s("url");
                self.user = s("username");
                self.secret = s("password");
                self.extra = t
                    .get("db")
                    .and_then(toml::Value::as_integer)
                    .map(|d| d.to_string())
                    .unwrap_or_default();
            }
            Source::Amqp => {
                let url = s("url");
                if url.is_empty() {
                    self.addr = format!("{}:{}", s("host"), port(5672));
                    self.extra = s("vhost");
                } else {
                    let c = rigel_messaging::amqp::AmqpConfig::from_url(&url)
                        .map_err(|e| e.to_string())?;
                    self.addr = format!("{}:{}", c.host, c.port);
                    self.user = c.username;
                    self.extra = c.vhost;
                    self.tls |= c.tls.enabled;
                    // A password in the URL (warned about when loading) still works.
                    if connection_password(&url).is_some() {
                        self.secret = c.password.unwrap_or_default();
                    }
                }
                for (k, f) in [("username", &mut self.user), ("vhost", &mut self.extra)] {
                    if let Some(v) = t.get(k).and_then(toml::Value::as_str) {
                        *f = v.to_owned();
                    }
                }
                if let Some(p) = t.get("password").and_then(toml::Value::as_str) {
                    self.secret = p.to_owned();
                }
            }
            Source::Mqtt => {
                self.addr = format!("{}:{}", s("host"), port(1883));
                self.user = s("username");
                self.secret = s("password");
                self.extra = s("client_id");
            }
            Source::Nats => {
                self.addr = match t.get("servers").and_then(toml::Value::as_array) {
                    Some(a) => a
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(","),
                    None => s("url"),
                };
                self.user = s("username");
                self.secret = if self.user.is_empty() {
                    s("token")
                } else {
                    s("password")
                };
            }
            Source::Sqs | Source::Sns => {
                self.addr = s("endpoint");
                self.extra = s("region");
            }
            Source::Kafka => {
                self.addr = match t.get("brokers") {
                    Some(toml::Value::Array(a)) => a
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(","),
                    _ => s("brokers"),
                };
                self.user = s("sasl_username");
                self.secret = s("sasl_password");
                self.kafka = Some(t.clone());
            }
            Source::PubSub | Source::ServiceBus => {
                return Err(format!(
                    "{} connections are set on the item (Item fields)",
                    self.source.name()
                ));
            }
        }
        Ok(())
    }
}

fn connection_password(url: &str) -> Option<&str> {
    rigel_model::connection::url_password(url)
}

fn url_password(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let creds = rest.split_once('@')?.0;
    creds.split_once(':').map(|(_, p)| p.to_owned())
}

/// Split a console line into arguments, honouring single and double quotes
/// and backslash escapes inside double quotes.
pub fn split_args(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut quote: Option<char> = None;
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => match it.next() {
                Some('n') => cur.push('\n'),
                Some('t') => cur.push('\t'),
                Some(o) => cur.push(o),
                None => return Err("dangling backslash".into()),
            },
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_arg = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_arg {
                    out.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_arg = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    if in_arg {
        out.push(cur);
    }
    Ok(out)
}

/// Commands that only read. Anything else needs "Allow writes".
const READ_ONLY: &[&str] = &[
    "GET",
    "MGET",
    "GETRANGE",
    "STRLEN",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "EXPIRETIME",
    "KEYS",
    "SCAN",
    "RANDOMKEY",
    "DBSIZE",
    "HGET",
    "HMGET",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HEXISTS",
    "HSCAN",
    "LRANGE",
    "LLEN",
    "LINDEX",
    "SMEMBERS",
    "SCARD",
    "SISMEMBER",
    "SRANDMEMBER",
    "SSCAN",
    "ZRANGE",
    "ZREVRANGE",
    "ZRANGEBYSCORE",
    "ZCARD",
    "ZCOUNT",
    "ZSCORE",
    "ZRANK",
    "ZSCAN",
    "XLEN",
    "XRANGE",
    "XREVRANGE",
    "XPENDING",
    "XINFO",
    "PING",
    "ECHO",
    "TIME",
    "INFO",
    "LOLWUT",
    "PUBSUB",
    "OBJECT",
    "BITCOUNT",
    "GETBIT",
    "PFCOUNT",
    "GEOPOS",
    "GEODIST",
    "GEOSEARCH",
];

/// Commands never sent from the console, even with writes allowed: they hold
/// the connection open or change the connection itself.
const NEVER: &[&str] = &[
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "MONITOR",
    "SYNC",
    "PSYNC",
    "SHUTDOWN",
    "BLPOP",
    "BRPOP",
    "BLMOVE",
    "BRPOPLPUSH",
    "WAIT",
    "DEBUG",
    // Refused by the database driver even with writes allowed; the console matches it.
    "FLUSHALL",
    "FLUSHDB",
    "SWAPDB",
    "CONFIG",
    "REPLICAOF",
    "SLAVEOF",
    "MIGRATE",
    "FAILOVER",
    "ACL",
    "MODULE",
    "KEYS",
    // Scripts run any command, past this list.
    "EVAL",
    "EVALSHA",
    "EVAL_RO",
    "EVALSHA_RO",
    "FCALL",
    "FCALL_RO",
    "FUNCTION",
    "SCRIPT",
];

/// Whether `args` may run. Read-only by default; `allow_writes` lifts that but
/// not the never list.
pub fn guard(args: &[String], allow_writes: bool) -> Result<(), String> {
    let Some(first) = args.first() else {
        return Err("Type a command".into());
    };
    let name = first.to_ascii_uppercase();
    if NEVER.contains(&name.as_str()) {
        return Err(format!("{name} is not available in the console"));
    }
    if READ_ONLY.contains(&name.as_str()) || allow_writes {
        return Ok(());
    }
    Err(format!(
        "{name} may change data. Turn on Allow writes to run it."
    ))
}

/// Messages a cloud queue "Receive" reads when the count field is empty.
pub const DEFAULT_RECEIVE: u32 = 10;

/// The "Receive N" count: empty means [`DEFAULT_RECEIVE`]; otherwise 1 to
/// [`rigel_queues::MAX_BROWSE`].
pub fn receive_count(text: &str) -> Result<u32, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(DEFAULT_RECEIVE);
    }
    let max = rigel_queues::MAX_BROWSE;
    match t.parse::<u32>() {
        Ok(n) if (1..=max).contains(&n) => Ok(n),
        _ => Err(format!("Receive count must be a number from 1 to {max}")),
    }
}

/// Render a JSON reply for the console.
pub fn reply_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(source: Source) -> Form {
        Form::new(source)
    }

    #[test]
    fn every_source_has_labels_and_a_unique_name() {
        let mut names: Vec<_> = Source::ALL.iter().map(|s| s.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Source::ALL.len());
        for s in Source::ALL {
            assert!(!s.labels().target.is_empty());
            assert_eq!(s.can_subscribe(), !s.labels().sub.is_empty());
            // Cloud queues are never watched; each has a receive warning.
            assert_eq!(s.receives_on_demand(), !s.receive_warning().is_empty());
        }
        let queues: Vec<_> = Source::ALL
            .into_iter()
            .filter(|s| s.receives_on_demand())
            .collect();
        assert_eq!(queues, [Source::Sqs, Source::PubSub, Source::ServiceBus]);
        assert_eq!(Source::Sqs.read_tab_name(), "Receive");
        assert_eq!(Source::Amqp.read_tab_name(), "Wait / Subscribe");
    }

    #[test]
    fn receive_count_defaults_and_is_bounded() {
        assert_eq!(receive_count(""), Ok(DEFAULT_RECEIVE));
        assert_eq!(receive_count(" 3 "), Ok(3));
        assert_eq!(
            receive_count(&rigel_queues::MAX_BROWSE.to_string()),
            Ok(rigel_queues::MAX_BROWSE)
        );
        for bad in ["0", "-1", "abc", "51", "1000000"] {
            assert!(receive_count(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redis_form_maps_url_tls_db_and_masks_url_password() {
        let mut f = form(Source::Redis);
        f.addr = "cache:6380".into();
        f.tls = true;
        f.extra = "3".into();
        f.user = "app".into();
        f.secret = "s3cretpw".into();
        let c = f.redis_config().unwrap();
        assert_eq!(c.url, "rediss://cache:6380");
        assert_eq!(c.db, Some(3));
        assert_eq!(c.password.as_deref(), Some("s3cretpw"));
        f.extra = "x".into();
        assert!(f.redis_config().is_err());
        f.addr = "redis://u:urlpass@h:1".into();
        assert!(f.secrets().contains(&"urlpass".to_owned()));
        assert!(
            form(Source::Redis)
                .redis_config()
                .unwrap()
                .url
                .starts_with("redis://127")
        );
    }

    #[test]
    fn redis_subscriptions_split_channels_and_patterns() {
        let mut f = form(Source::Redis);
        f.sub = "a, p:news.*, b".into();
        assert_eq!(
            f.redis_subscriptions(),
            (vec!["a".into(), "b".into()], vec!["news.*".into()])
        );
    }

    #[test]
    fn mqtt_amqp_nats_forms_map_to_requests() {
        let mut f = form(Source::Mqtt);
        f.addr = "broker.local:8883".into();
        f.tls = true;
        f.qos = 7;
        f.extra = "cid".into();
        let r = f.mqtt_request().unwrap();
        assert_eq!((r.host.as_str(), r.port, r.qos), ("broker.local", 8883, 2));
        assert!(r.tls.enabled);
        assert_eq!(r.client_id.as_deref(), Some("cid"));
        f.addr = "h:notaport".into();
        assert!(f.mqtt_request().is_err());

        let mut a = form(Source::Amqp);
        a.addr = "mq".into();
        a.extra = "prod".into();
        a.target = "orders:created".into();
        a.sub = "q1".into();
        let r = a.amqp_request().unwrap();
        assert_eq!(
            (r.host.as_str(), r.port, r.vhost.as_str()),
            ("mq", 5672, "prod")
        );
        assert_eq!(
            (r.exchange.as_str(), r.routing_key.as_str()),
            ("orders", "created")
        );
        assert_eq!(r.queue, "q1");
        a.target = "just-a-queue".into();
        let r = a.amqp_request().unwrap();
        assert_eq!(
            (r.exchange.as_str(), r.routing_key.as_str()),
            ("", "just-a-queue")
        );

        let mut n = form(Source::Nats);
        n.addr = "a:1, b:2".into();
        n.secret = "tok".into();
        n.target = "orders.>".into();
        let r = n.nats_request().unwrap();
        assert_eq!(r.servers, vec!["a:1", "b:2"]);
        assert!(matches!(r.auth, NatsAuthSpec::Token { .. }));
        n.user = "u".into();
        assert!(matches!(
            n.nats_request().unwrap().auth,
            NatsAuthSpec::UserPass { .. }
        ));
        n.extra = "/x.creds".into();
        assert!(matches!(
            n.nats_request().unwrap().auth,
            NatsAuthSpec::Creds { .. }
        ));
    }

    #[test]
    fn resolve_substitutes_variables_in_every_field() {
        let mut f = form(Source::Nats);
        f.addr = "{{host}}:4222".into();
        f.payload = "{{p}}".into();
        f.resolve(&|s| s.replace("{{host}}", "h").replace("{{p}}", "x"));
        assert_eq!((f.addr.as_str(), f.payload.as_str()), ("h:4222", "x"));
    }

    #[test]
    fn console_lines_split_with_quotes() {
        assert_eq!(split_args("GET  key").unwrap(), ["GET", "key"]);
        assert_eq!(
            split_args(r#"SET k "a b" 'c d' """#).unwrap(),
            ["SET", "k", "a b", "c d", ""]
        );
        assert_eq!(split_args(r#"ECHO "a\"b\n""#).unwrap(), ["ECHO", "a\"b\n"]);
        assert!(split_args("GET 'x").is_err());
        assert!(split_args("   ").unwrap().is_empty());
    }

    #[test]
    fn the_guard_is_read_only_until_writes_are_allowed() {
        let a = |s: &str| split_args(s).unwrap();
        assert!(guard(&a("get k"), false).is_ok());
        assert!(guard(&a("HGETALL h"), false).is_ok());
        assert!(guard(&a("SET k v"), false).is_err());
        assert!(guard(&a("flushall"), false).is_err());
        assert!(guard(&a("EVAL \"return 1\" 0"), false).is_err());
        assert!(guard(&a("CONFIG SET x y"), false).is_err());
        assert!(guard(&a("SET k v"), true).is_ok());
        assert!(guard(&a("DEL k"), true).is_ok());
        // Allow writes never unlocks wiping the server or running scripts.
        for cmd in [
            "FLUSHALL",
            "flushdb",
            "EVAL \"redis.call('FLUSHALL')\" 0",
            "CONFIG SET dir /tmp",
            "KEYS *",
        ] {
            assert!(guard(&a(cmd), true).is_err(), "{cmd}");
        }
        for never in ["SUBSCRIBE c", "monitor", "SHUTDOWN", "BLPOP q 0"] {
            assert!(guard(&a(never), true).is_err(), "{never}");
        }
        assert!(guard(&[], true).is_err());
    }

    #[test]
    fn replies_render_as_text_or_json() {
        assert_eq!(reply_text(&serde_json::json!("OK")), "OK");
        assert!(reply_text(&serde_json::json!([1, 2])).contains('1'));
    }
}
