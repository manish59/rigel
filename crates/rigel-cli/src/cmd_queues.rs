//! `rigel redis|sqs|sns|pubsub|servicebus ...`: send and receive on Redis and cloud queues.
//!
//! Secrets are only ever read from environment variables or key files, never from
//! command-line values, and are never printed.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rigel_queues::aws::{AwsCredentials, region_from_env};
use rigel_queues::pubsub::{PubSubAuth, PubSubClient, PubSubPublish, ServiceAccount};
use rigel_queues::redis_client::{RedisClient, RedisConfig, SentinelConfig};
use rigel_queues::servicebus::{ServiceBusClient, ServiceBusConfig, ServiceBusSend};
use rigel_queues::sns::{SnsClient, SnsPublish};
use rigel_queues::sqs::{SqsClient, SqsSend};
use rigel_queues::{
    BatchSource, Message, MessageFilter, MessageSource, WaitError, wait_for_message,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::json_out;

fn kv(s: &str, what: &str) -> Result<(String, String)> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .with_context(|| format!("{what} `{s}` must be NAME=VALUE"))
}

fn env_secret(name: &Option<String>, what: &str) -> Result<Option<String>> {
    name.as_deref()
        .map(|n| {
            std::env::var(n).with_context(|| format!("{what}: environment variable {n} is not set"))
        })
        .transpose()
}

/// Refuse a connection of `kind` when the governance policy refuses a host it reaches, as
/// `rigel run` does (RIGEL-AUDIT-093). `values` are the client's address settings (`url`,
/// `address`, `endpoint`); the connection is named after `kind`, and a trusted
/// `.rigel/policy.toml` is looked for in the current directory.
async fn check_policy(
    policy: &crate::cmd_policy::PolicyOpts,
    kind: &str,
    values: &[(&str, Vec<String>)],
    verify_tls: bool,
) -> Result<()> {
    crate::cmd_policy::check_direct_connect(
        policy,
        std::path::Path::new("."),
        kind,
        kind,
        values,
        verify_tls,
    )
    .await
}

/// Print `data` as the `--json` envelope or as pretty JSON.
fn out<T: Serialize>(command: &str, json: bool, ok: bool, data: &T) -> Result<bool> {
    if json {
        json_out::emit(command, ok, data, &[]);
    } else {
        println!("{}", serde_json::to_string_pretty(data)?);
    }
    Ok(ok)
}

/// Which received messages count (see `wait_for_message`).
#[derive(clap::Args, Default, Clone)]
pub struct MatchArgs {
    /// Only messages whose key equals this.
    #[arg(long)]
    pub match_key: Option<String>,
    /// Only messages whose body contains this text.
    #[arg(long)]
    pub match_body: Option<String>,
    /// Only messages whose JSON body has PATH=VALUE (`$.order.id=7`; VALUE is JSON or text).
    #[arg(long, value_name = "PATH=VALUE")]
    pub match_json: Option<String>,
    /// Only messages with this header, optionally NAME=VALUE.
    #[arg(long, value_name = "NAME[=VALUE]")]
    pub match_header: Option<String>,
}

impl MatchArgs {
    fn filter(&self) -> Result<MessageFilter> {
        let json_path = self
            .match_json
            .as_deref()
            .map(|s| {
                let (p, v) = kv(s, "--match-json")?;
                let v = serde_json::from_str(&v).unwrap_or(Value::String(v));
                Ok::<_, anyhow::Error>((p, v))
            })
            .transpose()?;
        let header = self
            .match_header
            .as_deref()
            .map(|s| match s.split_once('=') {
                Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
                None => (s.to_owned(), None),
            });
        Ok(MessageFilter {
            key: self.match_key.clone(),
            body_contains: self.match_body.clone(),
            json_path,
            header,
            ..Default::default()
        })
    }
}

/// How long and how many to receive.
#[derive(clap::Args, Clone)]
pub struct RecvArgs {
    /// Stop after this many matching messages.
    #[arg(long, default_value_t = 1)]
    pub count: usize,
    /// Give up after this long (exit code 1): `10`, `10s`, `500ms`, `2m`.
    #[arg(long, default_value_t = 10.0, value_parser = crate::cmd_messaging::seconds)]
    pub timeout: f64,
    #[command(flatten)]
    pub matching: MatchArgs,
}

#[derive(Serialize)]
struct Received {
    messages: Vec<Message>,
    timed_out: bool,
}

/// Collect up to `recv.count` matching messages from `source` within `recv.timeout`.
async fn collect(source: &mut dyn MessageSource, recv: &RecvArgs) -> Result<Received> {
    let filter = recv.matching.filter()?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(recv.timeout.max(0.0));
    let mut messages = Vec::new();
    let mut timed_out = false;
    while messages.len() < recv.count {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match wait_for_message(source, &filter, left).await {
            Ok(m) => messages.push(m),
            Err(WaitError::Timeout { .. }) => {
                timed_out = true;
                break;
            }
            Err(WaitError::Ended { .. }) => break,
            Err(WaitError::Source(e)) => return Err(e),
        }
    }
    Ok(Received {
        messages,
        timed_out,
    })
}

// ---------------------------------------------------------------- redis

/// `rigel redis`: pub/sub, streams and arbitrary commands.
#[derive(clap::Args)]
pub struct RedisArgs {
    #[command(subcommand)]
    pub command: RedisCommand,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    /// Server URL, redis:// or rediss:// (default: REDIS_URL, else redis://127.0.0.1:6379).
    #[arg(long, global = true)]
    pub url: Option<String>,
    /// ACL user name.
    #[arg(long, global = true)]
    pub user: Option<String>,
    /// Environment variable holding the password.
    #[arg(long, global = true, value_name = "ENV")]
    pub password_env: Option<String>,
    /// Database index.
    #[arg(long, global = true)]
    pub db: Option<i64>,
    /// PEM CA bundle to trust.
    #[arg(long, global = true)]
    pub ca_file: Option<PathBuf>,
    /// Skip TLS certificate verification (insecure).
    #[arg(long, global = true)]
    pub insecure: bool,
    /// Sentinel address (host:port); repeat for several. Needs --sentinel-master.
    #[arg(long, global = true)]
    pub sentinel: Vec<String>,
    /// Sentinel master name.
    #[arg(long, global = true)]
    pub sentinel_master: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum RedisCommand {
    /// Run any command and print the reply, e.g. `redis cmd GET key`.
    Cmd {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// PUBLISH a message.
    Publish { channel: String, message: String },
    /// SUBSCRIBE / PSUBSCRIBE and print messages.
    Subscribe {
        /// Channels to subscribe to.
        channels: Vec<String>,
        /// Patterns to subscribe to (PSUBSCRIBE).
        #[arg(short = 'p', long = "pattern")]
        patterns: Vec<String>,
        /// Buffered messages before the reader applies backpressure.
        #[arg(long, default_value_t = 1024)]
        buffer: usize,
        #[command(flatten)]
        recv: RecvArgs,
    },
    /// XADD an entry: `redis xadd orders sku=A1 qty=2`.
    Xadd {
        stream: String,
        /// FIELD=VALUE pairs.
        #[arg(required = true)]
        fields: Vec<String>,
        /// Explicit entry id (default `*`).
        #[arg(long)]
        id: Option<String>,
        /// Approximate MAXLEN trim.
        #[arg(long)]
        maxlen: Option<u64>,
    },
    /// XREAD (or XREADGROUP with --group) and print entries.
    Xread {
        stream: String,
        /// Read entries after this id (default: from now).
        #[arg(long)]
        from: Option<String>,
        /// Consumer group (created with MKSTREAM if missing); entries are acknowledged.
        #[arg(long, requires = "consumer")]
        group: Option<String>,
        /// Consumer name within the group.
        #[arg(long)]
        consumer: Option<String>,
        #[command(flatten)]
        recv: RecvArgs,
    },
    /// XREADGROUP: read entries as a consumer of a group (created with MKSTREAM when missing).
    /// Entries stay pending unless `--ack`. Use a group of your own, never the app's.
    Xreadgroup {
        stream: String,
        /// Consumer group.
        #[arg(long)]
        group: String,
        /// Consumer name within the group.
        #[arg(long)]
        consumer: String,
        /// Id a newly created group starts after (`$`: only new entries, `0`: the whole stream).
        #[arg(long, default_value = "$")]
        start: String,
        /// Acknowledge (XACK) the entries read. Without it they stay pending.
        #[arg(long)]
        ack: bool,
        #[command(flatten)]
        recv: RecvArgs,
    },
    /// XACK entries.
    Xack {
        stream: String,
        group: String,
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

/// Entry point for `rigel redis`.
pub async fn redis(args: RedisArgs, json: bool) -> Result<bool> {
    let sentinel = if args.sentinel.is_empty() {
        None
    } else {
        Some(SentinelConfig {
            addrs: args.sentinel.clone(),
            master: args
                .sentinel_master
                .clone()
                .context("--sentinel needs --sentinel-master")?,
            password: None,
        })
    };
    let cfg = RedisConfig {
        url: args
            .url
            .clone()
            .or_else(|| std::env::var("REDIS_URL").ok())
            .unwrap_or_else(|| "redis://127.0.0.1:6379".into()),
        username: args.user.clone(),
        password: env_secret(&args.password_env, "--password-env")?,
        db: args.db,
        ca_file: args.ca_file.clone(),
        insecure: args.insecure,
        sentinel,
        ..Default::default()
    };
    let sentinels = cfg.sentinel.as_ref().map(|s| s.addrs.clone());
    let mut values = vec![("url", vec![cfg.url.clone()])];
    values.extend(sentinels.map(|a| ("address", a)));
    check_policy(
        &args.policy,
        "redis",
        &values,
        !cfg.skips_tls_verification(),
    )
    .await?;
    let c = RedisClient::connect(&cfg).await?;
    match args.command {
        RedisCommand::Cmd { args } => out(
            "redis",
            json,
            true,
            &json!({ "reply": c.command(&args).await? }),
        ),
        RedisCommand::Publish { channel, message } => {
            let n = c.publish(&channel, message.as_bytes()).await?;
            out("redis", json, true, &json!({ "receivers": n }))
        }
        RedisCommand::Subscribe {
            channels,
            patterns,
            buffer,
            recv,
        } => {
            let mut sub = c.subscribe(&channels, &patterns, buffer).await?;
            let r = collect(&mut sub, &recv).await?;
            out("redis", json, !r.timed_out, &r)
        }
        RedisCommand::Xadd {
            stream,
            fields,
            id,
            maxlen,
        } => {
            let fields = fields
                .iter()
                .map(|f| kv(f, "field").map(|(k, v)| (k, v.into_bytes())))
                .collect::<Result<Vec<_>>>()?;
            let id = c.xadd(&stream, id.as_deref(), &fields, maxlen).await?;
            out("redis", json, true, &json!({ "id": id }))
        }
        RedisCommand::Xread {
            stream,
            from,
            group,
            consumer,
            recv,
        } => {
            let grp = match (&group, &consumer) {
                (Some(g), Some(cn)) => {
                    c.xgroup_create(&stream, g, "$", true).await?;
                    Some((g.as_str(), cn.as_str()))
                }
                _ => None,
            };
            let reader = c.stream_reader(&stream, from.as_deref(), grp).await?;
            let mut src = BatchSource::new(reader, Duration::from_millis(500));
            let r = collect(&mut src, &recv).await?;
            out("redis", json, !r.timed_out, &r)
        }
        RedisCommand::Xreadgroup {
            stream,
            group,
            consumer,
            start,
            ack,
            recv,
        } => {
            c.xgroup_create(&stream, &group, &start, true).await?;
            let mut reader = c
                .stream_reader(&stream, None, Some((group.as_str(), consumer.as_str())))
                .await?;
            if !ack {
                reader = reader.without_ack();
            }
            let mut src = BatchSource::new(reader, Duration::from_millis(500));
            let r = collect(&mut src, &recv).await?;
            out("redis", json, !r.timed_out, &r)
        }
        RedisCommand::Xack { stream, group, ids } => {
            let n = c.xack(&stream, &group, &ids).await?;
            out("redis", json, true, &json!({ "acknowledged": n }))
        }
    }
}

// ---------------------------------------------------------------- AWS

/// Credentials/region/endpoint shared by `sqs` and `sns`.
#[derive(clap::Args, Clone)]
pub struct AwsArgs {
    /// AWS region (default: AWS_REGION / AWS_DEFAULT_REGION).
    #[arg(long, global = true)]
    pub region: Option<String>,
    /// Endpoint override, e.g. http://localhost:4566 for LocalStack.
    #[arg(long, global = true)]
    pub endpoint: Option<String>,
    /// Named profile in ~/.aws/credentials (default: AWS_* environment variables).
    #[arg(long, global = true)]
    pub profile: Option<String>,
}

impl AwsArgs {
    fn parts(&self) -> Result<(AwsCredentials, String)> {
        let region = self
            .region
            .clone()
            .or_else(region_from_env)
            .context("no region: pass --region or set AWS_REGION")?;
        Ok((AwsCredentials::resolve(self.profile.as_deref())?, region))
    }
}

/// `rigel sqs`.
#[derive(clap::Args)]
pub struct SqsArgs {
    #[command(subcommand)]
    pub command: SqsCommand,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    #[command(flatten)]
    pub aws: AwsArgs,
}

#[derive(clap::Subcommand)]
pub enum SqsCommand {
    /// SendMessage.
    Send {
        queue_url: String,
        body: String,
        /// String message attribute NAME=VALUE (repeatable).
        #[arg(long = "attr")]
        attrs: Vec<String>,
        /// Delivery delay in seconds.
        #[arg(long)]
        delay: Option<u32>,
        /// FIFO message group id.
        #[arg(long)]
        group_id: Option<String>,
        /// FIFO deduplication id.
        #[arg(long)]
        dedup_id: Option<String>,
    },
    /// ReceiveMessage (long poll). Matching messages are deleted unless --keep; every other
    /// message received is released at once (visibility 0), never deleted.
    Receive {
        queue_url: String,
        /// Delete nothing: release matching messages too.
        #[arg(long)]
        keep: bool,
        #[command(flatten)]
        recv: RecvArgs,
    },
    /// PurgeQueue (deletes every message).
    Purge { queue_url: String },
}

/// Entry point for `rigel sqs`.
pub async fn sqs(args: SqsArgs, json: bool) -> Result<bool> {
    let (creds, region) = args.aws.parts()?;
    let mut c = SqsClient::new(creds, &region)?;
    if let Some(e) = &args.aws.endpoint {
        c = c.endpoint(e.clone());
    }
    let endpoint = vec![c.endpoint_url().to_owned()];
    check_policy(&args.policy, "sqs", &[("endpoint", endpoint)], true).await?;
    match args.command {
        SqsCommand::Send {
            queue_url,
            body,
            attrs,
            delay,
            group_id,
            dedup_id,
        } => {
            let attributes = attrs
                .iter()
                .map(|a| kv(a, "--attr"))
                .collect::<Result<Vec<_>>>()?;
            let id = c
                .send(
                    &queue_url,
                    &SqsSend {
                        body,
                        delay_seconds: delay,
                        group_id,
                        dedup_id,
                        attributes,
                    },
                )
                .await?;
            out("sqs", json, true, &json!({ "message_id": id }))
        }
        SqsCommand::Receive {
            queue_url,
            keep,
            recv,
        } => {
            let mut consumer = c.consumer(&queue_url);
            consumer.delete = !keep;
            let wait = Duration::from_secs_f64(recv.timeout.clamp(1.0, 20.0));
            let mut src = BatchSource::new(consumer, wait);
            let r = collect(&mut src, &recv).await?;
            out("sqs", json, !r.timed_out, &r)
        }
        SqsCommand::Purge { queue_url } => {
            c.purge(&queue_url).await?;
            out("sqs", json, true, &json!({ "purged": queue_url }))
        }
    }
}

/// `rigel sns`.
#[derive(clap::Args)]
pub struct SnsArgs {
    #[command(subcommand)]
    pub command: SnsCommand,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    #[command(flatten)]
    pub aws: AwsArgs,
}

#[derive(clap::Subcommand)]
pub enum SnsCommand {
    /// Publish to a topic.
    Publish {
        topic_arn: String,
        message: String,
        #[arg(long)]
        subject: Option<String>,
        /// String message attribute NAME=VALUE (repeatable).
        #[arg(long = "attr")]
        attrs: Vec<String>,
        /// FIFO message group id.
        #[arg(long)]
        group_id: Option<String>,
        /// FIFO deduplication id.
        #[arg(long)]
        dedup_id: Option<String>,
    },
}

/// Entry point for `rigel sns`.
pub async fn sns(args: SnsArgs, json: bool) -> Result<bool> {
    let (creds, region) = args.aws.parts()?;
    let mut c = SnsClient::new(creds, &region)?;
    if let Some(e) = &args.aws.endpoint {
        c = c.endpoint(e.clone());
    }
    let endpoint = vec![c.endpoint_url().to_owned()];
    check_policy(&args.policy, "sns", &[("endpoint", endpoint)], true).await?;
    let SnsCommand::Publish {
        topic_arn,
        message,
        subject,
        attrs,
        group_id,
        dedup_id,
    } = args.command;
    let attributes = attrs
        .iter()
        .map(|a| kv(a, "--attr"))
        .collect::<Result<Vec<_>>>()?;
    let id = c
        .publish(&SnsPublish {
            topic_arn,
            message,
            subject,
            group_id,
            dedup_id,
            attributes,
        })
        .await?;
    out("sns", json, true, &json!({ "message_id": id }))
}

// ---------------------------------------------------------------- Pub/Sub

/// `rigel pubsub`: Google Cloud Pub/Sub.
#[derive(clap::Args)]
pub struct PubsubArgs {
    #[command(subcommand)]
    pub command: PubsubCommand,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    /// Project id (default: the key file's project_id, or GOOGLE_CLOUD_PROJECT).
    #[arg(long, global = true)]
    pub project: Option<String>,
    /// Endpoint override; PUBSUB_EMULATOR_HOST (host:port) is honored when unset.
    #[arg(long, global = true)]
    pub endpoint: Option<String>,
    /// Service account key file (default: GOOGLE_APPLICATION_CREDENTIALS).
    #[arg(long, global = true)]
    pub credentials_file: Option<PathBuf>,
    /// Environment variable holding an access token (e.g. from gcloud).
    #[arg(long, global = true, value_name = "ENV")]
    pub token_env: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum PubsubCommand {
    /// Publish a message.
    Publish {
        topic: String,
        data: String,
        /// Message attribute NAME=VALUE (repeatable).
        #[arg(long = "attr")]
        attrs: Vec<String>,
        /// Ordering key.
        #[arg(long)]
        ordering_key: Option<String>,
    },
    /// Pull messages. Matching messages are acknowledged unless --no-ack; every other
    /// message pulled is released at once (modifyAckDeadline 0).
    Pull {
        subscription: String,
        /// Acknowledge nothing: release matching messages too.
        #[arg(long)]
        no_ack: bool,
        #[command(flatten)]
        recv: RecvArgs,
    },
}

/// Entry point for `rigel pubsub`.
pub async fn pubsub(args: PubsubArgs, json: bool) -> Result<bool> {
    let emulator = std::env::var("PUBSUB_EMULATOR_HOST")
        .ok()
        .filter(|h| !h.is_empty());
    let key = match (
        &args.credentials_file,
        std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS"),
    ) {
        (Some(p), _) => Some(ServiceAccount::from_file(p)?),
        (None, Some(p)) if emulator.is_none() && args.token_env.is_none() => {
            Some(ServiceAccount::from_file(std::path::Path::new(&p))?)
        }
        _ => None,
    };
    let project = args
        .project
        .clone()
        .or_else(|| std::env::var("GOOGLE_CLOUD_PROJECT").ok())
        .or_else(|| key.as_ref().and_then(|k| k.project_id.clone()))
        .context("no project: pass --project or set GOOGLE_CLOUD_PROJECT")?;
    let auth = if let Some(t) = env_secret(&args.token_env, "--token-env")? {
        PubSubAuth::Bearer(t)
    } else if let Some(k) = key {
        PubSubAuth::ServiceAccount(k)
    } else if emulator.is_some() || args.endpoint.is_some() {
        PubSubAuth::None
    } else {
        bail!(
            "no credentials: pass --credentials-file, --token-env or set GOOGLE_APPLICATION_CREDENTIALS"
        );
    };
    let mut c = PubSubClient::new(&project, auth)?;
    if let Some(e) = &args.endpoint {
        c = c.endpoint(e.clone());
    } else if let Some(h) = emulator {
        c = c.endpoint(format!("http://{h}"));
    }
    let endpoint = vec![c.endpoint_url().to_owned()];
    check_policy(&args.policy, "pubsub", &[("endpoint", endpoint)], true).await?;
    match args.command {
        PubsubCommand::Publish {
            topic,
            data,
            attrs,
            ordering_key,
        } => {
            let attributes = attrs
                .iter()
                .map(|a| kv(a, "--attr"))
                .collect::<Result<Vec<_>>>()?;
            let ids = c
                .publish(
                    &topic,
                    &[PubSubPublish {
                        data: data.into_bytes(),
                        attributes,
                        ordering_key,
                    }],
                )
                .await?;
            out("pubsub", json, true, &json!({ "message_ids": ids }))
        }
        PubsubCommand::Pull {
            subscription,
            no_ack,
            recv,
        } => {
            let mut consumer = c.consumer(&subscription);
            consumer.ack = !no_ack;
            let mut src =
                BatchSource::new(consumer, Duration::from_secs_f64(recv.timeout.max(1.0)));
            let r = collect(&mut src, &recv).await?;
            out("pubsub", json, !r.timed_out, &r)
        }
    }
}

// ---------------------------------------------------------------- Service Bus

/// `rigel servicebus`: Azure Service Bus queues and topic subscriptions.
#[derive(clap::Args)]
pub struct ServicebusArgs {
    #[command(subcommand)]
    pub command: ServicebusCommand,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
    /// Environment variable holding the connection string.
    #[arg(
        long,
        global = true,
        value_name = "ENV",
        default_value = "AZURE_SERVICEBUS_CONNECTION_STRING"
    )]
    pub connection_string_env: String,
    /// Endpoint override (emulator), e.g. http://localhost:5300.
    #[arg(long, global = true)]
    pub endpoint: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum ServicebusCommand {
    /// Send a message to a queue or topic.
    Send {
        entity: String,
        body: String,
        #[arg(long)]
        content_type: Option<String>,
        #[arg(long)]
        message_id: Option<String>,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Custom property NAME=VALUE (repeatable).
        #[arg(long = "prop")]
        props: Vec<String>,
    },
    /// Peek-lock receive. Matching messages are completed unless --no-complete; every other
    /// message is abandoned at once. ENTITY is a queue or
    /// `topic/subscriptions/name`.
    Receive {
        entity: String,
        /// Complete nothing: abandon matching messages too.
        #[arg(long)]
        no_complete: bool,
        #[command(flatten)]
        recv: RecvArgs,
    },
}

/// Entry point for `rigel servicebus`.
pub async fn servicebus(args: ServicebusArgs, json: bool) -> Result<bool> {
    let cs = std::env::var(&args.connection_string_env).with_context(|| {
        format!(
            "environment variable {} is not set",
            args.connection_string_env
        )
    })?;
    let mut cfg = ServiceBusConfig::from_connection_string(&cs)?;
    if let Some(e) = &args.endpoint {
        cfg = cfg.with_endpoint(e);
    }
    let endpoint = vec![cfg.endpoint.clone()];
    check_policy(&args.policy, "servicebus", &[("endpoint", endpoint)], true).await?;
    let c = ServiceBusClient::new(cfg)?;
    match args.command {
        ServicebusCommand::Send {
            entity,
            body,
            content_type,
            message_id,
            session_id,
            label,
            props,
        } => {
            let properties = props
                .iter()
                .map(|p| kv(p, "--prop"))
                .collect::<Result<Vec<_>>>()?;
            c.send(
                &entity,
                &ServiceBusSend {
                    body: body.into_bytes(),
                    content_type,
                    message_id,
                    session_id,
                    label,
                    properties,
                },
            )
            .await?;
            out("servicebus", json, true, &json!({ "sent": entity }))
        }
        ServicebusCommand::Receive {
            entity,
            no_complete,
            recv,
        } => {
            let mut consumer = c.consumer(&entity);
            consumer.complete = !no_complete;
            let mut src = BatchSource::new(
                consumer,
                Duration::from_secs_f64(recv.timeout.clamp(1.0, 30.0)),
            );
            let r = collect(&mut src, &recv).await?;
            out("servicebus", json, !r.timed_out, &r)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_args_build_a_filter() {
        let m = MatchArgs {
            match_json: Some("$.order.id=7".into()),
            match_header: Some("type=created".into()),
            match_body: Some("x".into()),
            match_key: Some("k".into()),
        };
        let f = m.filter().unwrap();
        assert_eq!(f.json_path, Some(("$.order.id".into(), json!(7))));
        assert_eq!(f.header, Some(("type".into(), Some("created".into()))));
        let t = MatchArgs {
            match_json: Some("$.s=abc".into()),
            ..Default::default()
        };
        assert_eq!(t.filter().unwrap().json_path.unwrap().1, json!("abc"));
        assert!(
            MatchArgs {
                match_json: Some("nope".into()),
                ..Default::default()
            }
            .filter()
            .is_err()
        );
    }
}
