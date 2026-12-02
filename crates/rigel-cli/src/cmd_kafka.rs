//! `rigel kafka ...`: Kafka cluster, groups, consume and produce.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rigel_stream::config::{KafkaProfile, SaslConfig, TlsConfig};
use rigel_stream::filter::{JsonPathFilter, MessageFilter};
use rigel_stream::kafka::{KafkaClient, NewTopicSpec};
use rigel_stream::pipeline::Pipeline;
use rigel_stream::registry::RegistryConfig;
use rigel_stream::{ConsumeSpec, ProduceSpec, StartPosition, StreamClient};

#[derive(clap::Args)]
pub struct KafkaArgs {
    #[command(subcommand)]
    pub command: KafkaCommand,
    #[command(flatten)]
    pub conn: ConnArgs,
}

/// Connection options shared by every subcommand.
#[derive(clap::Args)]
pub struct ConnArgs {
    /// Saved profile: a path, or a name under `<dir>/kafka/<name>.kafka.toml`.
    #[arg(long, global = true)]
    pub profile: Option<String>,
    /// Collection directory used to find named profiles.
    #[arg(long, global = true, default_value = ".")]
    pub dir: PathBuf,
    /// Bootstrap servers (overrides the profile).
    #[arg(long, global = true)]
    pub brokers: Option<String>,
    /// SASL mechanism: PLAIN, SCRAM-SHA-256, SCRAM-SHA-512, OAUTHBEARER.
    #[arg(long, global = true)]
    pub sasl: Option<String>,
    /// SASL username.
    #[arg(long, global = true)]
    pub sasl_username: Option<String>,
    /// Environment variable holding the SASL password.
    #[arg(long, global = true)]
    pub sasl_password_env: Option<String>,
    /// Environment variable holding an OAUTHBEARER token.
    #[arg(long, global = true)]
    pub oauth_token_env: Option<String>,
    /// AWS region: authenticate to MSK with IAM (credentials from AWS_* env vars).
    #[arg(long, global = true)]
    pub aws_msk_iam_region: Option<String>,
    /// Use TLS.
    #[arg(long, global = true)]
    pub tls: bool,
    /// CA bundle (PEM).
    #[arg(long, global = true)]
    pub ca_file: Option<PathBuf>,
    /// Do not verify the broker certificate (insecure).
    #[arg(long, global = true)]
    pub insecure: bool,
    /// Schema Registry URL.
    #[arg(long, global = true)]
    pub registry_url: Option<String>,
    /// Schema Registry basic-auth user.
    #[arg(long, global = true)]
    pub registry_user: Option<String>,
    /// Environment variable with the Schema Registry password.
    #[arg(long, global = true)]
    pub registry_password_env: Option<String>,
    /// Environment variable with a Schema Registry bearer token.
    #[arg(long, global = true)]
    pub registry_token_env: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum KafkaCommand {
    /// List brokers and topics.
    Topics,
    /// Show a topic's partitions, offsets and configs.
    Describe {
        /// Topic name.
        topic: String,
    },
    /// Create a topic.
    CreateTopic {
        /// Topic name.
        topic: String,
        /// Partition count.
        #[arg(long, default_value_t = 1)]
        partitions: i32,
        /// Replication factor.
        #[arg(long, default_value_t = 1)]
        replication: i32,
        /// Topic config `key=value` (repeatable).
        #[arg(long = "config", value_name = "K=V")]
        configs: Vec<String>,
    },
    /// Delete a topic. Destructive: requires --yes.
    DeleteTopic {
        /// Topic name.
        topic: String,
        /// Confirm the deletion.
        #[arg(long)]
        yes: bool,
    },
    /// List consumer groups, or show lag for one with --lag.
    Groups {
        /// Show per-partition lag for this group.
        #[arg(long)]
        lag: Option<String>,
        /// Restrict lag to these topics (repeatable).
        #[arg(long = "topic")]
        topics: Vec<String>,
    },
    /// Stream messages as JSON lines.
    Consume(ConsumeArgs),
    /// Produce messages.
    Produce(ProduceArgs),
}

#[derive(clap::Args)]
pub struct ConsumeArgs {
    /// Topic to read.
    pub topic: String,
    /// Where to start: earliest, latest, an offset number, or `ts:<epoch-ms|RFC3339>`.
    #[arg(long, default_value = "latest")]
    pub from: String,
    /// Stop after this many matching messages.
    #[arg(short = 'n', long)]
    pub max_messages: Option<u64>,
    /// Stop after this many seconds.
    #[arg(long)]
    pub duration: Option<f64>,
    /// Stop when the end of every partition (as of start) is reached.
    #[arg(long)]
    pub until_end: bool,
    /// Only these partitions (repeatable).
    #[arg(long = "partition")]
    pub partitions: Vec<i32>,
    /// Consumer group (a throwaway group is used otherwise).
    #[arg(long)]
    pub group: Option<String>,
    /// Commit offsets for the group (never done unless asked).
    #[arg(long)]
    pub commit: bool,
    /// Keep only messages whose key equals this.
    #[arg(long)]
    pub key: Option<String>,
    /// Keep only messages with this header `name=value` (repeatable).
    #[arg(long = "header", value_name = "NAME=VALUE")]
    pub headers: Vec<String>,
    /// Keep only messages where this JSONPath selects something.
    #[arg(long)]
    pub jsonpath: Option<String>,
    /// With --jsonpath: a selected value must equal this (JSON or string).
    #[arg(long, requires = "jsonpath")]
    pub jsonpath_eq: Option<String>,
    /// Keep only messages whose value contains this text.
    #[arg(long)]
    pub contains: Option<String>,
    /// Do not decode Schema Registry wire format even if a registry is configured.
    #[arg(long)]
    pub no_decode: bool,
}

#[derive(clap::Args)]
pub struct ProduceArgs {
    /// Topic to write to.
    pub topic: String,
    /// Message key.
    #[arg(short, long)]
    pub key: Option<String>,
    /// Message value as text.
    #[arg(short, long, conflicts_with = "file")]
    pub value: Option<String>,
    /// Read the value from this file.
    #[arg(short, long)]
    pub file: Option<PathBuf>,
    /// Header `name=value` (repeatable).
    #[arg(short = 'H', long = "header", value_name = "NAME=VALUE")]
    pub headers: Vec<String>,
    /// Target partition.
    #[arg(long)]
    pub partition: Option<i32>,
    /// Send this many copies (load testing).
    #[arg(short = 'n', long, default_value_t = 1)]
    pub count: u32,
    /// Send each line of the value (or stdin) as its own message.
    #[arg(long)]
    pub lines: bool,
    /// Encode the JSON value with the latest schema of this subject.
    #[arg(long, conflicts_with = "schema_id")]
    pub schema_subject: Option<String>,
    /// Encode the JSON value with this schema id.
    #[arg(long)]
    pub schema_id: Option<i32>,
    /// Protobuf message (full name) to encode as; default is the first message.
    #[arg(long)]
    pub message_name: Option<String>,
}

fn profile_from(c: &ConnArgs) -> Result<KafkaProfile> {
    let mut p = match &c.profile {
        Some(name) => KafkaProfile::resolve(name, &c.dir)?,
        None => KafkaProfile::default(),
    };
    if let Some(b) = &c.brokers {
        p.brokers = b.clone();
    }
    if c.sasl.is_some()
        || c.sasl_username.is_some()
        || c.oauth_token_env.is_some()
        || c.aws_msk_iam_region.is_some()
    {
        let s = p.sasl.get_or_insert_with(SaslConfig::default);
        if let Some(m) = &c.sasl {
            s.mechanism = Some(m.parse()?);
        }
        if c.aws_msk_iam_region.is_some() && s.mechanism.is_none() {
            s.mechanism = Some(rigel_stream::config::SaslMechanism::OAuthBearer);
        }
        if let Some(u) = &c.sasl_username {
            s.username = Some(u.clone());
        }
        if let Some(e) = &c.sasl_password_env {
            s.password_env = Some(e.clone());
        }
        if let Some(e) = &c.oauth_token_env {
            s.oauth_token_env = Some(e.clone());
        }
        if let Some(r) = &c.aws_msk_iam_region {
            s.aws_msk_iam_region = Some(r.clone());
        }
    } else if let (Some(e), Some(s)) = (&c.sasl_password_env, p.sasl.as_mut()) {
        s.password_env = Some(e.clone());
    }
    if c.tls || c.ca_file.is_some() || c.insecure {
        let t = p.tls.get_or_insert_with(TlsConfig::default);
        t.enabled = true;
        if let Some(f) = &c.ca_file {
            t.ca_file = Some(f.clone());
        }
        t.insecure_skip_verify |= c.insecure;
    }
    if let Some(url) = &c.registry_url {
        let r = p.registry.get_or_insert_with(RegistryConfig::default);
        r.url = url.clone();
        if let Some(u) = &c.registry_user {
            r.username = Some(u.clone());
        }
        if let Some(e) = &c.registry_password_env {
            r.password_env = Some(e.clone());
        }
        if let Some(e) = &c.registry_token_env {
            r.bearer_token_env = Some(e.clone());
        }
    }
    if p.brokers.is_empty() {
        bail!("no brokers: pass --brokers or --profile");
    }
    Ok(p)
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn split_kv(s: &str, what: &str) -> Result<(String, String)> {
    s.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .with_context(|| format!("{what} `{s}` must be NAME=VALUE"))
}

/// Entry point for `rigel kafka`.
pub async fn run(args: KafkaArgs) -> Result<()> {
    let profile = profile_from(&args.conn)?;
    let client = KafkaClient::new(&profile)?;
    match args.command {
        KafkaCommand::Topics => print_json(&client.cluster().await?),
        KafkaCommand::Describe { topic } => print_json(&client.describe_topic(&topic).await?),
        KafkaCommand::CreateTopic {
            topic,
            partitions,
            replication,
            configs,
        } => {
            let configs = configs
                .iter()
                .map(|c| split_kv(c, "--config"))
                .collect::<Result<Vec<_>>>()?;
            client
                .create_topic(&NewTopicSpec {
                    name: topic.clone(),
                    partitions,
                    replication,
                    configs,
                })
                .await?;
            eprintln!("created topic {topic}");
            Ok(())
        }
        KafkaCommand::DeleteTopic { topic, yes } => {
            if !yes {
                bail!("deleting topic `{topic}` is destructive: re-run with --yes to confirm");
            }
            client.delete_topic(&topic).await?;
            eprintln!("deleted topic {topic}");
            Ok(())
        }
        KafkaCommand::Groups {
            lag: Some(g),
            topics,
        } => print_json(&client.group_lag(&g, &topics).await?),
        KafkaCommand::Groups { lag: None, .. } => print_json(&client.groups().await?),
        KafkaCommand::Consume(a) => consume(&client, a).await,
        KafkaCommand::Produce(a) => produce(&client, a).await,
    }
}

async fn consume(client: &KafkaClient, a: ConsumeArgs) -> Result<()> {
    let start = parse_start(&a.from)?;
    let filter = MessageFilter {
        key_equals: a.key,
        header_equals: a
            .headers
            .iter()
            .map(|h| split_kv(h, "--header"))
            .collect::<Result<_>>()?,
        jsonpath: a
            .jsonpath
            .as_deref()
            .map(|p| JsonPathFilter::new(p, a.jsonpath_eq.as_deref()))
            .transpose()?,
        contains: a.contains,
    };
    let spec = ConsumeSpec {
        destination: a.topic,
        start,
        partitions: (!a.partitions.is_empty()).then_some(a.partitions),
        group: a.group,
        commit: a.commit,
        stop_at_end: a.until_end,
        max_duration: a.duration.map(Duration::from_secs_f64),
    };
    let registry = if a.no_decode {
        None
    } else {
        client.registry.clone()
    };
    let out = std::io::stdout();
    let pipeline = Pipeline {
        registry,
        filter,
        limit: a.max_messages,
        sink: Box::new(move |v| {
            let mut w = out.lock();
            // A closed pipe (e.g. `| head`) ends the run quietly.
            if writeln!(w, "{v}").and_then(|()| w.flush()).is_err() {
                std::process::exit(0);
            }
        }),
    };
    let summary = client.consume(spec, pipeline.into_handler()).await?;
    eprintln!(
        "read {} message(s){}",
        summary.received,
        if summary.timed_out {
            " (duration reached)"
        } else {
            ""
        }
    );
    Ok(())
}

fn parse_start(s: &str) -> Result<StartPosition> {
    match s {
        "earliest" | "beginning" => Ok(StartPosition::Earliest),
        "latest" | "end" => Ok(StartPosition::Latest),
        _ => {
            if let Some(ts) = s.strip_prefix("ts:") {
                return Ok(StartPosition::Timestamp(parse_timestamp(ts)?));
            }
            s.parse::<i64>().map(StartPosition::Offset).map_err(|_| {
                anyhow::anyhow!(
                    "--from must be earliest, latest, an offset, or ts:<time>; got `{s}`"
                )
            })
        }
    }
}

/// Epoch milliseconds, or an RFC 3339 time such as `2024-05-01T12:00:00Z` / `+02:00`.
pub fn parse_timestamp(s: &str) -> Result<i64> {
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    let bad = || anyhow::anyhow!("invalid time `{s}` (use epoch milliseconds or RFC 3339)");
    let (date, rest) = s.split_once(['T', 't', ' ']).ok_or_else(bad)?;
    let mut d = date.split('-');
    let (y, m, day) = (
        d.next()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(bad)?,
        d.next()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(bad)?,
        d.next()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(bad)?,
    );
    let (time, offset_secs) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0)
    } else if let Some(i) = rest.rfind(['+', '-']) {
        let (t, off) = rest.split_at(i);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let (oh, om) = off[1..].split_once(':').ok_or_else(bad)?;
        let secs = oh.parse::<i64>().map_err(|_| bad())? * 3600
            + om.parse::<i64>().map_err(|_| bad())? * 60;
        (t, sign * secs)
    } else {
        (rest, 0)
    };
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.split(':');
    let h = t
        .next()
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or_else(bad)?;
    let mi = t
        .next()
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or_else(bad)?;
    let se = t.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let millis = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<3}")[..3]
            .parse::<i64>()
            .map_err(|_| bad())?
    };
    // days from civil (Howard Hinnant).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok(((days * 86_400 + h * 3600 + mi * 60 + se - offset_secs) * 1000) + millis)
}

async fn produce(client: &KafkaClient, a: ProduceArgs) -> Result<()> {
    let headers = a
        .headers
        .iter()
        .map(|h| split_kv(h, "--header").map(|(k, v)| (k, v.into_bytes())))
        .collect::<Result<Vec<_>>>()?;
    let raw: Vec<u8> = match (&a.value, &a.file) {
        (Some(v), _) => v.clone().into_bytes(),
        (None, Some(f)) => tokio::fs::read(f)
            .await
            .with_context(|| format!("reading {}", f.display()))?,
        (None, None) => {
            let mut buf = Vec::new();
            std::io::stdin()
                .read_to_end(&mut buf)
                .context("reading stdin")?;
            buf
        }
    };
    let values: Vec<Vec<u8>> = if a.lines {
        raw.split(|&b| b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
            .filter(|l| !l.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    } else {
        // Drop one trailing newline from piped/file input (text editors add it).
        let v = if a.value.is_none() {
            raw.strip_suffix(b"\n").map_or(raw.clone(), <[u8]>::to_vec)
        } else {
            raw
        };
        vec![v]
    };
    let registry: Option<Arc<_>> = client.registry.clone();
    let started = Instant::now();
    let mut total = 0usize;
    for v in values {
        let value = if a.schema_subject.is_some() || a.schema_id.is_some() {
            let reg = registry
                .as_ref()
                .context("--schema-subject/--schema-id need --registry-url")?;
            let json: serde_json::Value =
                serde_json::from_slice(&v).context("value is not valid JSON")?;
            Some(match (&a.schema_subject, a.schema_id) {
                (Some(s), _) => reg.encode(s, &json, a.message_name.as_deref()).await?,
                (None, Some(id)) => {
                    reg.encode_with_id(id, &json, a.message_name.as_deref())
                        .await?
                }
                (None, None) => unreachable!("guarded above"),
            })
        } else {
            Some(v)
        };
        let reports = client
            .produce(ProduceSpec {
                destination: a.topic.clone(),
                key: a.key.clone().map(String::into_bytes),
                value,
                headers: headers.clone(),
                partition: a.partition,
                count: a.count,
            })
            .await?;
        total += reports.len();
        if reports.len() <= 20 {
            for r in &reports {
                println!("{}", serde_json::to_string(r)?);
            }
        } else if let (Some(first), Some(last)) = (reports.first(), reports.last()) {
            println!(
                "{}",
                serde_json::json!({"produced": reports.len(), "first": first, "last": last})
            );
        }
    }
    let secs = started.elapsed().as_secs_f64();
    eprintln!(
        "produced {total} message(s) in {secs:.2}s ({:.0} msg/s)",
        total as f64 / secs.max(1e-9)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_times() {
        assert_eq!(parse_timestamp("1700000000000").unwrap(), 1_700_000_000_000);
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(
            parse_timestamp("2015-08-30T12:36:00Z").unwrap(),
            1_440_938_160_000
        );
        assert_eq!(
            parse_timestamp("2015-08-30T14:36:00.250+02:00").unwrap(),
            1_440_938_160_250
        );
        assert!(parse_timestamp("yesterday").is_err());
    }

    #[test]
    fn parses_start() {
        assert_eq!(parse_start("earliest").unwrap(), StartPosition::Earliest);
        assert_eq!(parse_start("42").unwrap(), StartPosition::Offset(42));
        assert_eq!(parse_start("ts:5").unwrap(), StartPosition::Timestamp(5));
        assert!(parse_start("nope").is_err());
    }
}
