//! `rigel mqtt|amqp|nats pub|sub`: message-broker clients on the command line.
//!
//! Every command takes either flags or a saved request (`--file x.mqtt.toml`); flags override
//! the file. `{{var}}` placeholders resolve from `--var KEY=VALUE`. Passwords and tokens are
//! only read from environment variables (`--password-env`), never from argv.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rigel_engine::interpolate;
use rigel_messaging::amqp::{AmqpClient, AmqpConfig, Binding, ExchangeType, QueueDeclare};
use rigel_messaging::model::{
    self, AmqpRequest, MqttRequest, NatsAuthSpec, NatsRequest, Pair, WillSpec,
};
use rigel_messaging::mqtt::MqttClient;
use rigel_messaging::nats::{NatsAckPolicy, NatsClient, NatsDeliver};
use rigel_messaging::payload::{self, PayloadFormat, Received};
use rigel_script::VariableScopes;
use serde_json::json;

/// Options shared by every subcommand.
#[derive(clap::Args)]
pub struct CommonOpts {
    /// Saved request (`*.mqtt.toml`, `*.amqp.toml`, `*.nats.toml`); flags override it.
    #[arg(long, global = true)]
    pub file: Option<PathBuf>,
    /// Variable for `{{name}}` placeholders: KEY=VALUE (repeatable).
    #[arg(long = "var", value_name = "KEY=VALUE", global = true)]
    pub vars: Vec<String>,
    /// Print one JSON object per line.
    #[arg(long, global = true)]
    pub json: bool,
    /// Use TLS.
    #[arg(long, global = true)]
    pub tls: bool,
    /// Extra CA bundle (PEM).
    #[arg(long, global = true)]
    pub ca_file: Option<PathBuf>,
    /// Client certificate (PEM) for mTLS.
    #[arg(long, global = true, requires = "client_key")]
    pub client_cert: Option<PathBuf>,
    /// Client private key (PEM) for mTLS.
    #[arg(long, global = true, requires = "client_cert")]
    pub client_key: Option<PathBuf>,
    /// Do not verify the server certificate (insecure).
    #[arg(short = 'k', long, global = true)]
    pub insecure: bool,
}

/// Clap parser for a time limit in seconds: a bare number, or `500ms`, `30s`, `2m`, `1h`.
pub(crate) fn seconds(s: &str) -> Result<f64, String> {
    rigel_model::load::parse_duration(s).map(|d| d.as_secs_f64())
}

/// Receive limits for `sub`.
#[derive(clap::Args)]
pub struct RecvOpts {
    /// Stop after this many messages.
    #[arg(short = 'n', long)]
    pub count: Option<usize>,
    /// Stop after this long: `30`, `30s`, `500ms`, `2m`.
    #[arg(long, value_parser = seconds)]
    pub duration: Option<f64>,
}

/// Payload options for `pub`.
#[derive(clap::Args)]
pub struct PayloadOpts {
    /// Payload (omit when using --payload-file).
    pub payload: Option<String>,
    /// Read the payload from a file (`-` for stdin).
    #[arg(long)]
    pub payload_file: Option<PathBuf>,
    /// Payload format: text, json, base64.
    #[arg(long)]
    pub format: Option<PayloadFormat>,
}

fn scopes(vars: &[String]) -> Result<VariableScopes> {
    let mut s = VariableScopes::default();
    for v in vars {
        let (k, val) = v
            .split_once('=')
            .with_context(|| format!("--var expects KEY=VALUE, got {v:?}"))?;
        s.environment.insert(k.to_owned(), val.to_owned());
    }
    Ok(s)
}

fn env_secret(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("environment variable {name} is not set"))
}

fn apply_tls(c: &CommonOpts, t: &mut rigel_messaging::TlsOptions) {
    t.enabled |= c.tls || c.ca_file.is_some() || c.client_cert.is_some() || c.insecure;
    if c.ca_file.is_some() {
        t.ca_file.clone_from(&c.ca_file);
    }
    if c.client_cert.is_some() {
        t.client_cert.clone_from(&c.client_cert);
        t.client_key.clone_from(&c.client_key);
    }
    t.insecure |= c.insecure;
}

async fn read_payload(p: &PayloadOpts) -> Result<Option<String>> {
    match (&p.payload, &p.payload_file) {
        (Some(_), Some(_)) => bail!("use either PAYLOAD or --payload-file"),
        (Some(s), None) => Ok(Some(s.clone())),
        (None, Some(f)) if f.as_os_str() == "-" => {
            use tokio::io::AsyncReadExt;
            let mut s = String::new();
            tokio::io::stdin().read_to_string(&mut s).await?;
            Ok(Some(s))
        }
        (None, Some(f)) => Ok(Some(
            tokio::fs::read_to_string(f)
                .await
                .with_context(|| f.display().to_string())?,
        )),
        (None, None) => Ok(None),
    }
}

fn print(r: &Received, json: bool) {
    if json {
        println!("{}", r.to_json());
        return;
    }
    match r.text() {
        Some(t) => println!("{}\t{t}", r.destination),
        None => println!(
            "{}\t<{} bytes binary> {}",
            r.destination,
            r.payload.len(),
            r.to_json()["payload_base64"].as_str().unwrap_or("")
        ),
    }
}

fn report(json: bool, v: serde_json::Value, human: String) {
    if json {
        println!("{v}");
    } else {
        eprintln!("{human}");
    }
}

/// Print messages from `next` until `count` or `duration` is reached (or forever).
async fn receive<F, Fut>(opts: &RecvOpts, json: bool, mut next: F) -> Result<()>
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = rigel_messaging::Result<Option<Received>>>,
{
    let deadline = opts
        .duration
        .map(|d| tokio::time::Instant::now() + Duration::from_secs_f64(d.max(0.0)));
    let mut seen = 0usize;
    loop {
        if opts.count.is_some_and(|n| seen >= n) {
            return Ok(());
        }
        let wait = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return Ok(());
                }
                left
            }
            None => Duration::from_secs(3600),
        };
        if let Some(m) = next(wait).await? {
            print(&m, json);
            seen += 1;
        }
    }
}

/// Refuse the connection when the governance policy refuses `addr` (`host:port`, or server
/// URLs), as `rigel run` does (RIGEL-AUDIT-093). It is named after the saved request
/// (`--file`), else the protocol; a trusted `.rigel/policy.toml` is looked for in the saved
/// request's collection, else the current directory.
async fn check_policy(
    common: &CommonOpts,
    policy: &crate::cmd_policy::PolicyOpts,
    saved_name: &str,
    kind: &str,
    key: &str,
    addrs: Vec<String>,
    verify_tls: bool,
) -> Result<()> {
    let dir = common
        .file
        .as_deref()
        .and_then(Path::parent)
        .map(|d| {
            if d.as_os_str().is_empty() {
                Path::new(".")
            } else {
                d
            }
        })
        .and_then(crate::cmd_send::find_collection_root)
        .unwrap_or_else(|| PathBuf::from("."));
    let name = if common.file.is_some() && !saved_name.is_empty() {
        saved_name
    } else {
        kind
    };
    crate::cmd_policy::check_direct_connect(policy, &dir, name, kind, &[(key, addrs)], verify_tls)
        .await
}

/// `host:port`, the host in brackets when it is an IPv6 address.
fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

// ---- MQTT ----------------------------------------------------------------------------------

/// `rigel mqtt` arguments.
#[derive(clap::Args)]
pub struct MqttArgs {
    #[command(subcommand)]
    pub command: MqttCommand,
    #[command(flatten)]
    pub common: CommonOpts,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    /// Broker host.
    #[arg(long, global = true)]
    pub host: Option<String>,
    /// Broker port (default 1883).
    #[arg(long, global = true)]
    pub port: Option<u16>,
    /// Client id.
    #[arg(long, global = true)]
    pub client_id: Option<String>,
    /// Start with a persistent session instead of a clean one.
    #[arg(long, global = true)]
    pub no_clean_session: bool,
    /// Keep-alive seconds.
    #[arg(long, global = true)]
    pub keep_alive: Option<u16>,
    /// Username.
    #[arg(long, global = true)]
    pub username: Option<String>,
    /// Environment variable holding the password.
    #[arg(long, global = true)]
    pub password_env: Option<String>,
    /// Last-will topic.
    #[arg(long, global = true)]
    pub will_topic: Option<String>,
    /// Last-will payload.
    #[arg(long, global = true, default_value = "")]
    pub will_payload: String,
    /// Last-will QoS.
    #[arg(long, global = true, default_value_t = 0)]
    pub will_qos: u8,
    /// Last-will retain flag.
    #[arg(long, global = true)]
    pub will_retain: bool,
}

#[derive(clap::Subcommand)]
pub enum MqttCommand {
    /// Publish a message.
    Pub {
        /// Topic (overrides the saved request).
        topic: Option<String>,
        #[command(flatten)]
        payload: PayloadOpts,
        /// QoS 0, 1 or 2.
        #[arg(long)]
        qos: Option<u8>,
        /// Set the retain flag.
        #[arg(long)]
        retain: bool,
    },
    /// Subscribe and print messages.
    Sub {
        /// Topic filter, `+` and `#` wildcards (overrides the saved request).
        filter: Option<String>,
        /// QoS 0, 1 or 2.
        #[arg(long)]
        qos: Option<u8>,
        #[command(flatten)]
        recv: RecvOpts,
    },
}

async fn mqtt_request(a: &MqttArgs) -> Result<MqttRequest> {
    let mut r: MqttRequest = match &a.common.file {
        Some(f) => model::load(f)?,
        None => MqttRequest::new("cli", "localhost"),
    };
    if let Some(h) = &a.host {
        r.host.clone_from(h);
    }
    if let Some(p) = a.port {
        r.port = p;
    }
    if a.client_id.is_some() {
        r.client_id.clone_from(&a.client_id);
    }
    r.clean_session &= !a.no_clean_session;
    if let Some(k) = a.keep_alive {
        r.keep_alive_secs = k;
    }
    if a.username.is_some() {
        r.username.clone_from(&a.username);
    }
    if let Some(e) = &a.password_env {
        r.password = Some(env_secret(e)?);
    }
    if let Some(t) = &a.will_topic {
        r.will = Some(WillSpec {
            topic: t.clone(),
            payload: a.will_payload.clone(),
            qos: a.will_qos,
            retain: a.will_retain,
        });
    }
    apply_tls(&a.common, &mut r.tls);
    let vars = scopes(&a.common.vars)?;
    r.resolve(&|s| interpolate(s, &vars));
    Ok(r)
}

/// Run `rigel mqtt`.
pub async fn mqtt(a: MqttArgs) -> Result<()> {
    let mut r = mqtt_request(&a).await?;
    let addr = vec![host_port(&r.host, r.port)];
    check_policy(
        &a.common,
        &a.policy,
        &r.name,
        "mqtt",
        "address",
        addr,
        !r.tls.insecure,
    )
    .await?;
    let json = a.common.json;
    match a.command {
        MqttCommand::Pub {
            topic,
            payload,
            qos,
            retain,
        } => {
            if let Some(t) = topic {
                r.topic = t;
            }
            if let Some(p) = read_payload(&payload).await? {
                r.payload = interpolate(&p, &scopes(&a.common.vars)?);
            }
            if let Some(f) = payload.format {
                r.format = f;
            }
            r.qos = qos.unwrap_or(r.qos);
            r.retain |= retain;
            let bytes = payload::encode(&r.payload, r.format)?;
            let c = MqttClient::connect(&r.config()).await?;
            c.publish(&r.topic, bytes.clone(), r.qos, r.retain).await?;
            report(
                json,
                json!({"published": r.topic, "bytes": bytes.len(), "qos": r.qos, "retain": r.retain}),
                format!("published {} bytes to {}", bytes.len(), r.topic),
            );
            c.disconnect().await;
        }
        MqttCommand::Sub { filter, qos, recv } => {
            if let Some(f) = filter {
                r.topic = f;
            }
            if r.topic.is_empty() {
                bail!("no topic filter given");
            }
            let c = MqttClient::connect(&r.config()).await?;
            c.subscribe(&r.topic, qos.unwrap_or(r.qos)).await?;
            receive(&recv, json, |w| c.recv(w)).await?;
            if c.dropped() > 0 {
                eprintln!("warning: {} messages dropped (buffer full)", c.dropped());
            }
            c.disconnect().await;
        }
    }
    Ok(())
}

// ---- AMQP ----------------------------------------------------------------------------------

/// `rigel amqp` arguments.
#[derive(clap::Args)]
pub struct AmqpArgs {
    #[command(subcommand)]
    pub command: AmqpCommand,
    #[command(flatten)]
    pub common: CommonOpts,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    /// Broker URL: `amqp[s]://user@host:port/vhost` (password via --password-env).
    #[arg(long, global = true)]
    pub url: Option<String>,
    /// Broker host.
    #[arg(long, global = true)]
    pub host: Option<String>,
    /// Broker port (default 5672).
    #[arg(long, global = true)]
    pub port: Option<u16>,
    /// Virtual host.
    #[arg(long, global = true)]
    pub vhost: Option<String>,
    /// Username.
    #[arg(long, global = true)]
    pub username: Option<String>,
    /// Environment variable holding the password.
    #[arg(long, global = true)]
    pub password_env: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum AmqpCommand {
    /// Publish a message.
    Pub {
        #[command(flatten)]
        payload: PayloadOpts,
        /// Exchange (empty = default exchange).
        #[arg(long)]
        exchange: Option<String>,
        /// Routing key (the queue name for the default exchange).
        #[arg(long)]
        routing_key: Option<String>,
        /// Error out if the message cannot be routed.
        #[arg(long)]
        mandatory: bool,
        /// Persistent delivery.
        #[arg(long)]
        persistent: bool,
        /// content-type property.
        #[arg(long)]
        content_type: Option<String>,
        /// Header `Name: value` (repeatable).
        #[arg(short = 'H', long = "header")]
        headers: Vec<String>,
        /// reply-to property.
        #[arg(long)]
        reply_to: Option<String>,
        /// correlation-id property.
        #[arg(long)]
        correlation_id: Option<String>,
    },
    /// Consume from a queue and print messages.
    Sub {
        /// Queue name (overrides the saved request).
        queue: Option<String>,
        /// Declare the queue first.
        #[arg(long)]
        declare: bool,
        /// With --declare: durable queue.
        #[arg(long)]
        durable: bool,
        /// With --declare: exclusive queue.
        #[arg(long)]
        exclusive: bool,
        /// With --declare: auto-delete queue.
        #[arg(long)]
        auto_delete: bool,
        /// Bind to `exchange:routing_key` (repeatable).
        #[arg(long = "bind", value_name = "EXCHANGE:KEY")]
        binds: Vec<String>,
        /// Declare the bound exchanges with this type first (direct, fanout, topic, headers).
        #[arg(long)]
        declare_exchange: Option<ExchangeType>,
        /// Prefetch count.
        #[arg(long)]
        prefetch: Option<u16>,
        #[command(flatten)]
        recv: RecvOpts,
    },
}

async fn amqp_request(a: &AmqpArgs) -> Result<AmqpRequest> {
    let mut r: AmqpRequest = match &a.common.file {
        Some(f) => model::load(f)?,
        None => AmqpRequest::new("cli", "localhost"),
    };
    if let Some(u) = &a.url {
        let c = AmqpConfig::from_url(u)?;
        r.host = c.host;
        r.port = c.port;
        r.vhost = c.vhost;
        r.username = Some(c.username);
        r.tls.enabled |= c.tls.enabled;
    }
    if let Some(h) = &a.host {
        r.host.clone_from(h);
    }
    if let Some(p) = a.port {
        r.port = p;
    }
    if let Some(v) = &a.vhost {
        r.vhost.clone_from(v);
    }
    if a.username.is_some() {
        r.username.clone_from(&a.username);
    }
    if let Some(e) = &a.password_env {
        r.password = Some(env_secret(e)?);
    }
    apply_tls(&a.common, &mut r.tls);
    let vars = scopes(&a.common.vars)?;
    r.resolve(&|s| interpolate(s, &vars));
    Ok(r)
}

/// Run `rigel amqp`.
pub async fn amqp(a: AmqpArgs) -> Result<()> {
    let mut r = amqp_request(&a).await?;
    let addr = vec![host_port(&r.host, r.port)];
    check_policy(
        &a.common,
        &a.policy,
        &r.name,
        "amqp",
        "address",
        addr,
        !r.tls.insecure,
    )
    .await?;
    let json = a.common.json;
    match a.command {
        AmqpCommand::Pub {
            payload,
            exchange,
            routing_key,
            mandatory,
            persistent,
            content_type,
            headers,
            reply_to,
            correlation_id,
        } => {
            let vars = scopes(&a.common.vars)?;
            if let Some(e) = exchange {
                r.exchange = interpolate(&e, &vars);
            }
            if let Some(k) = routing_key {
                r.routing_key = interpolate(&k, &vars);
            }
            r.mandatory |= mandatory;
            r.persistent |= persistent;
            if content_type.is_some() {
                r.content_type = content_type.map(|c| interpolate(&c, &vars));
            }
            for h in headers {
                let (name, value) = payload::parse_header(&interpolate(&h, &vars))?;
                r.headers.push(Pair { name, value });
            }
            if let Some(p) = read_payload(&payload).await? {
                r.payload = interpolate(&p, &vars);
            }
            if let Some(f) = payload.format {
                r.format = f;
            }
            let bytes = payload::encode(&r.payload, r.format)?;
            let mut spec = r.publish_spec();
            spec.reply_to = reply_to;
            spec.correlation_id = correlation_id;
            let c = AmqpClient::connect(&r.config()).await?;
            c.publish(&spec, &bytes).await?;
            report(
                json,
                json!({"published": spec.routing_key, "exchange": spec.exchange, "bytes": bytes.len()}),
                format!(
                    "published {} bytes to exchange {:?} with key {:?}",
                    bytes.len(),
                    spec.exchange,
                    spec.routing_key
                ),
            );
            c.close().await;
        }
        AmqpCommand::Sub {
            queue,
            declare,
            durable,
            exclusive,
            auto_delete,
            binds,
            declare_exchange,
            prefetch,
            recv,
        } => {
            let vars = scopes(&a.common.vars)?;
            if let Some(q) = queue {
                r.queue = interpolate(&q, &vars);
            }
            if declare || durable || exclusive || auto_delete {
                let d = r.declare.get_or_insert(QueueDeclare {
                    durable: false,
                    exclusive: false,
                    auto_delete: false,
                });
                d.durable |= durable;
                d.exclusive |= exclusive;
                d.auto_delete |= auto_delete;
            }
            for b in binds {
                let (exchange, routing_key) = b.split_once(':').unwrap_or((b.as_str(), ""));
                r.bindings.push(Binding {
                    exchange: interpolate(exchange, &vars),
                    declare_type: declare_exchange,
                    routing_key: interpolate(routing_key, &vars),
                });
            }
            if let Some(p) = prefetch {
                r.prefetch = p;
            }
            let c = AmqpClient::connect(&r.config()).await?;
            let sub = c.consume(&r.consume_spec()).await?;
            receive(&recv, json, |w| sub.recv(w)).await?;
            if sub.dropped() > 0 {
                eprintln!("warning: {} messages dropped (buffer full)", sub.dropped());
            }
            drop(sub);
            c.close().await;
        }
    }
    Ok(())
}

// ---- NATS ----------------------------------------------------------------------------------

/// `rigel nats` arguments.
#[derive(clap::Args)]
pub struct NatsArgs {
    #[command(subcommand)]
    pub command: NatsCommand,
    #[command(flatten)]
    pub common: CommonOpts,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    /// Server URL (repeatable; default 127.0.0.1:4222).
    #[arg(long = "server", global = true)]
    pub servers: Vec<String>,
    /// Username.
    #[arg(long, global = true)]
    pub user: Option<String>,
    /// Environment variable holding the password.
    #[arg(long, global = true)]
    pub password_env: Option<String>,
    /// Environment variable holding an auth token.
    #[arg(long, global = true)]
    pub token_env: Option<String>,
    /// Environment variable holding an NKey seed.
    #[arg(long, global = true)]
    pub nkey_env: Option<String>,
    /// `.creds` file (JWT + NKey).
    #[arg(long, global = true)]
    pub creds: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
pub enum NatsCommand {
    /// Publish a message (optionally into JetStream, waiting for the ack).
    Pub {
        /// Subject (overrides the saved request).
        subject: Option<String>,
        #[command(flatten)]
        payload: PayloadOpts,
        /// Reply subject.
        #[arg(long)]
        reply: Option<String>,
        /// Header `Name: value` (repeatable).
        #[arg(short = 'H', long = "header")]
        headers: Vec<String>,
        /// Publish with JetStream and wait for the acknowledgement.
        #[arg(long)]
        jetstream: bool,
    },
    /// Subscribe (core NATS, or a JetStream consumer with --stream) and print messages.
    Sub {
        /// Subject or wildcard (`*`, `>`) (overrides the saved request).
        subject: Option<String>,
        /// Queue group.
        #[arg(long)]
        queue: Option<String>,
        /// JetStream stream to consume from.
        #[arg(long)]
        stream: Option<String>,
        /// Durable consumer name.
        #[arg(long, requires = "stream")]
        durable: Option<String>,
        /// JetStream ack policy: explicit, all, none.
        #[arg(long, requires = "stream")]
        ack_policy: Option<NatsAckPolicy>,
        /// JetStream deliver policy: all, new, last.
        #[arg(long, requires = "stream")]
        deliver: Option<NatsDeliver>,
        #[command(flatten)]
        recv: RecvOpts,
    },
    /// Send a request and print the first reply.
    Req {
        /// Subject.
        subject: Option<String>,
        #[command(flatten)]
        payload: PayloadOpts,
        /// Header `Name: value` (repeatable).
        #[arg(short = 'H', long = "header")]
        headers: Vec<String>,
        /// Reply timeout in seconds.
        #[arg(long, default_value_t = 5.0)]
        timeout: f64,
    },
}

async fn nats_request(a: &NatsArgs) -> Result<NatsRequest> {
    let mut r: NatsRequest = match &a.common.file {
        Some(f) => model::load(f)?,
        None => NatsRequest::new("cli", vec!["127.0.0.1:4222".into()]),
    };
    if !a.servers.is_empty() {
        r.servers.clone_from(&a.servers);
    }
    let chosen = [
        a.user.is_some(),
        a.token_env.is_some(),
        a.nkey_env.is_some(),
        a.creds.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if chosen > 1 {
        bail!("use only one of --user, --token-env, --nkey-env and --creds");
    }
    if let Some(u) = &a.user {
        r.auth = NatsAuthSpec::UserPass {
            user: u.clone(),
            password: match &a.password_env {
                Some(e) => env_secret(e)?,
                None => String::new(),
            },
        };
    } else if let Some(e) = &a.token_env {
        r.auth = NatsAuthSpec::Token {
            token: env_secret(e)?,
        };
    } else if let Some(e) = &a.nkey_env {
        r.auth = NatsAuthSpec::Nkey {
            seed: env_secret(e)?,
        };
    } else if let Some(f) = &a.creds {
        r.auth = NatsAuthSpec::Creds { file: f.clone() };
    }
    apply_tls(&a.common, &mut r.tls);
    let vars = scopes(&a.common.vars)?;
    r.resolve(&|s| interpolate(s, &vars));
    Ok(r)
}

fn add_headers(r: &mut NatsRequest, headers: Vec<String>, vars: &VariableScopes) -> Result<()> {
    for h in headers {
        let (name, value) = payload::parse_header(&interpolate(&h, vars))?;
        r.headers.push(Pair { name, value });
    }
    Ok(())
}

fn header_pairs(r: &NatsRequest) -> Vec<(String, String)> {
    r.headers
        .iter()
        .map(|p| (p.name.clone(), p.value.clone()))
        .collect()
}

/// Run `rigel nats`.
pub async fn nats(a: NatsArgs) -> Result<()> {
    let mut r = nats_request(&a).await?;
    let servers = r.servers.clone();
    check_policy(
        &a.common,
        &a.policy,
        &r.name,
        "nats",
        "servers",
        servers,
        !r.tls.insecure,
    )
    .await?;
    let json = a.common.json;
    let vars = scopes(&a.common.vars)?;
    match a.command {
        NatsCommand::Pub {
            subject,
            payload,
            reply,
            headers,
            jetstream,
        } => {
            if let Some(s) = subject {
                r.subject = interpolate(&s, &vars);
            }
            if reply.is_some() {
                r.reply = reply.map(|x| interpolate(&x, &vars));
            }
            add_headers(&mut r, headers, &vars)?;
            if let Some(p) = read_payload(&payload).await? {
                r.payload = interpolate(&p, &vars);
            }
            if let Some(f) = payload.format {
                r.format = f;
            }
            let bytes = payload::encode(&r.payload, r.format)?;
            let n = bytes.len();
            let c = NatsClient::connect(&r.config().await?).await?;
            if jetstream {
                let ack = c
                    .jetstream_publish(&r.subject, &header_pairs(&r), bytes)
                    .await?;
                report(
                    json,
                    json!({"published": r.subject, "bytes": n, "stream": ack.stream,
                           "sequence": ack.sequence, "duplicate": ack.duplicate}),
                    format!(
                        "published {n} bytes to {} (stream {}, seq {})",
                        r.subject, ack.stream, ack.sequence
                    ),
                );
            } else {
                c.publish(&r.subject, r.reply.as_deref(), &header_pairs(&r), bytes)
                    .await?;
                report(
                    json,
                    json!({"published": r.subject, "bytes": n}),
                    format!("published {n} bytes to {}", r.subject),
                );
            }
            c.close().await;
        }
        NatsCommand::Sub {
            subject,
            queue,
            stream,
            durable,
            ack_policy,
            deliver,
            recv,
        } => {
            if let Some(s) = subject {
                r.subject = interpolate(&s, &vars);
            }
            if queue.is_some() {
                r.queue = queue;
            }
            if stream.is_some() {
                r.stream = stream;
            }
            if durable.is_some() {
                r.durable = durable;
            }
            if let Some(p) = ack_policy {
                r.ack_policy = p;
            }
            if let Some(d) = deliver {
                r.deliver = d;
            }
            let c = NatsClient::connect(&r.config().await?).await?;
            let sub = match r.consumer() {
                Some(spec) => c.jetstream_consume(&spec).await?,
                None => {
                    if r.subject.is_empty() {
                        bail!("no subject given");
                    }
                    c.subscribe(&r.subject, r.queue.as_deref()).await?
                }
            };
            receive(&recv, json, |w| sub.recv(w)).await?;
            if sub.dropped() > 0 {
                eprintln!("warning: {} messages dropped (buffer full)", sub.dropped());
            }
            drop(sub);
            c.close().await;
        }
        NatsCommand::Req {
            subject,
            payload,
            headers,
            timeout,
        } => {
            if let Some(s) = subject {
                r.subject = interpolate(&s, &vars);
            }
            add_headers(&mut r, headers, &vars)?;
            if let Some(p) = read_payload(&payload).await? {
                r.payload = interpolate(&p, &vars);
            }
            if let Some(f) = payload.format {
                r.format = f;
            }
            let bytes = payload::encode(&r.payload, r.format)?;
            let mut cfg = r.config().await?;
            cfg.request_timeout = Duration::from_secs_f64(timeout.clamp(0.1, 3600.0));
            let c = NatsClient::connect(&cfg).await?;
            let reply = c.request(&r.subject, &header_pairs(&r), bytes).await?;
            print(&reply, json);
            c.close().await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Parser)]
    struct M {
        #[command(flatten)]
        a: MqttArgs,
    }
    #[derive(Parser)]
    struct N {
        #[command(flatten)]
        a: NatsArgs,
    }
    #[derive(Parser)]
    struct A {
        #[command(flatten)]
        a: AmqpArgs,
    }

    #[tokio::test]
    async fn mqtt_flags_override_file_and_resolve_vars() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.mqtt.toml");
        std::fs::write(
            &f,
            "name='x'\nhost='{{broker}}'\nport=1999\ntopic='t/{{id}}'\nusername='u'\n",
        )
        .unwrap();
        let m = M::try_parse_from([
            "t",
            "--file",
            f.to_str().unwrap(),
            "--var",
            "broker=mq.local",
            "--var",
            "id=7",
            "--keep-alive",
            "10",
            "--will-topic",
            "lwt",
            "--tls",
            "--no-clean-session",
            "pub",
            "--qos",
            "1",
            "hello",
        ])
        .unwrap();
        let r = mqtt_request(&m.a).await.unwrap();
        assert_eq!(
            (r.host.as_str(), r.port, r.topic.as_str()),
            ("mq.local", 1999, "t/7")
        );
        assert_eq!(r.keep_alive_secs, 10);
        assert!(!r.clean_session && r.tls.enabled);
        assert_eq!(r.will.unwrap().topic, "lwt");
    }

    #[tokio::test]
    async fn password_comes_from_env_not_argv() {
        // A variable the test process already has: tests never write the environment, since
        // another test thread may be reading it (RIGEL-AUDIT-064).
        let want = std::env::var("PATH").unwrap();
        let m = M::try_parse_from([
            "t",
            "--username",
            "bob",
            "--password-env",
            "PATH",
            "sub",
            "a/#",
        ])
        .unwrap();
        let r = mqtt_request(&m.a).await.unwrap();
        assert_eq!(r.password.as_deref(), Some(want.as_str()));
        let m =
            M::try_parse_from(["t", "--password-env", "RIGEL_NOPE_NOT_SET", "sub", "a"]).unwrap();
        let e = mqtt_request(&m.a).await.unwrap_err().to_string();
        assert!(e.contains("RIGEL_NOPE_NOT_SET"));
        assert!(M::try_parse_from(["t", "--password", "x", "sub", "a"]).is_err());
    }

    #[tokio::test]
    async fn nats_auth_options_are_exclusive() {
        let n = N::try_parse_from(["t", "--user", "a", "--creds", "x", "sub", "s"]).unwrap();
        assert!(nats_request(&n.a).await.is_err());
        let n = N::try_parse_from(["t", "--server", "h:1", "--server", "h:2", "sub", "s"]).unwrap();
        assert_eq!(nats_request(&n.a).await.unwrap().servers, ["h:1", "h:2"]);
    }

    #[tokio::test]
    async fn amqp_url_fills_request() {
        let a = A::try_parse_from([
            "t",
            "--url",
            "amqps://bob@mq:5671/%2fprod",
            "--vhost",
            "/override",
            "sub",
            "q",
        ])
        .unwrap();
        let r = amqp_request(&a.a).await.unwrap();
        assert_eq!(
            (r.host.as_str(), r.port, r.vhost.as_str()),
            ("mq", 5671, "/override")
        );
        assert!(r.tls.enabled);
        assert_eq!(r.username.as_deref(), Some("bob"));
    }

    #[tokio::test]
    async fn nats_pub_end_to_end_against_a_fake_server() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            s.write_all(b"INFO {\"server_id\":\"f\",\"version\":\"2.10.0\",\"proto\":1,\"headers\":true,\"max_payload\":1048576}\r\n")
                .await
                .unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            let mut pongs = 0;
            loop {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&seen).into_owned();
                while text.matches("PING").count() > pongs {
                    s.write_all(b"PONG\r\n").await.unwrap();
                    pongs += 1;
                }
                if text.contains("PUB demo.subject") && text.contains("hi-7") {
                    // Let the client's flush PING be answered, then stop.
                    if text.matches("PING").count() >= 2 {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&seen).into_owned()
        });
        let n = N::try_parse_from([
            "t",
            "--server",
            &format!("127.0.0.1:{port}"),
            "--var",
            "n=7",
            "pub",
            "demo.subject",
            "hi-{{n}}",
        ])
        .unwrap();
        nats(n.a).await.unwrap();
        let wire = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert!(wire.contains("PUB demo.subject 4\r\nhi-7"), "{wire}");
    }
}
