//! Kafka view-model: connection form to profile, consume and produce plans,
//! time parsing and record rendering. Pure logic, unit tested.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rigel_stream::config::{KafkaProfile, SaslConfig, SaslMechanism, TlsConfig};
use rigel_stream::filter::{JsonPathFilter, MessageFilter};
use rigel_stream::registry::RegistryConfig;
use rigel_stream::{ConsumeSpec, ProduceSpec, StartPosition};
use serde_json::Value;

use crate::panels::protocols::model::{Dir, Line, parse_num, parse_pairs};

/// SASL choice of the ad-hoc form.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sasl {
    /// No SASL.
    #[default]
    None,
    /// PLAIN.
    Plain,
    /// SCRAM-SHA-256.
    Scram256,
    /// SCRAM-SHA-512.
    Scram512,
    /// OAUTHBEARER with a static token.
    OAuth,
}

impl Sasl {
    /// All choices in display order.
    pub const ALL: [Sasl; 5] = [
        Sasl::None,
        Sasl::Plain,
        Sasl::Scram256,
        Sasl::Scram512,
        Sasl::OAuth,
    ];

    /// Button caption.
    pub fn name(self) -> &'static str {
        match self {
            Sasl::None => "No SASL",
            Sasl::Plain => "PLAIN",
            Sasl::Scram256 => "SCRAM-256",
            Sasl::Scram512 => "SCRAM-512",
            Sasl::OAuth => "OAuth",
        }
    }

    /// The mechanism as saved in a Kafka item (empty: no SASL).
    pub fn key(self) -> &'static str {
        match self {
            Sasl::None => "",
            Sasl::Plain => "plain",
            Sasl::Scram256 => "scram-sha-256",
            Sasl::Scram512 => "scram-sha-512",
            Sasl::OAuth => "oauthbearer",
        }
    }

    /// The choice for a saved mechanism (unknown or empty: none).
    pub fn from_key(k: &str) -> Sasl {
        match k.trim().to_ascii_lowercase().as_str() {
            "plain" => Sasl::Plain,
            "scram-sha-256" | "scram256" => Sasl::Scram256,
            "scram-sha-512" | "scram512" => Sasl::Scram512,
            "oauthbearer" | "oauth" => Sasl::OAuth,
            _ => Sasl::None,
        }
    }
}

/// The ad-hoc connection form.
#[derive(Clone, Debug, Default)]
pub struct Form {
    /// Bootstrap servers.
    pub brokers: String,
    /// TLS on.
    pub tls: bool,
    /// Skip server certificate verification.
    pub insecure: bool,
    /// CA bundle path.
    pub ca: String,
    /// SASL mechanism.
    pub sasl: Sasl,
    /// SASL user.
    pub username: String,
    /// SASL password or OAuth token.
    pub secret: String,
    /// Schema Registry URL.
    pub registry: String,
    /// Client id (empty: `rigel-desktop`).
    pub client_id: String,
}

impl Form {
    /// Apply `f` (variable substitution) to every text field.
    pub fn resolve(&mut self, f: &dyn Fn(&str) -> String) {
        for s in [
            &mut self.brokers,
            &mut self.ca,
            &mut self.username,
            &mut self.secret,
            &mut self.registry,
            &mut self.client_id,
        ] {
            *s = f(s);
        }
    }

    /// Build a profile from the form.
    pub fn profile(&self) -> Result<KafkaProfile, String> {
        let brokers = self.brokers.trim();
        if brokers.is_empty() {
            return Err("Enter bootstrap servers, e.g. localhost:9092".into());
        }
        let sasl = match self.sasl {
            Sasl::None => None,
            Sasl::OAuth => {
                if self.secret.trim().is_empty() {
                    return Err("OAuth needs a token".into());
                }
                Some(SaslConfig {
                    mechanism: Some(SaslMechanism::OAuthBearer),
                    oauth_token: Some(self.secret.trim().to_owned()),
                    ..SaslConfig::default()
                })
            }
            m => {
                if self.username.trim().is_empty() {
                    return Err("SASL needs a user name".into());
                }
                Some(SaslConfig {
                    mechanism: Some(match m {
                        Sasl::Scram256 => SaslMechanism::ScramSha256,
                        Sasl::Scram512 => SaslMechanism::ScramSha512,
                        _ => SaslMechanism::Plain,
                    }),
                    username: Some(self.username.trim().to_owned()),
                    password: Some(self.secret.clone()),
                    ..SaslConfig::default()
                })
            }
        };
        let tls = (self.tls || self.insecure).then(|| TlsConfig {
            enabled: true,
            ca_file: Some(self.ca.trim())
                .filter(|c| !c.is_empty())
                .map(PathBuf::from),
            insecure_skip_verify: self.insecure,
            ..TlsConfig::default()
        });
        let registry = Some(self.registry.trim())
            .filter(|u| !u.is_empty())
            .map(|u| RegistryConfig {
                url: u.to_owned(),
                username: None,
                password: None,
                password_env: None,
                bearer_token: None,
                bearer_token_env: None,
                timeout_ms: None,
                ..RegistryConfig::default()
            });
        Ok(KafkaProfile {
            brokers: brokers.to_owned(),
            client_id: Some(
                Some(self.client_id.trim())
                    .filter(|c| !c.is_empty())
                    .unwrap_or("rigel-desktop")
                    .to_owned(),
            ),
            sasl,
            tls,
            registry,
            ..KafkaProfile::default()
        })
    }

    /// Values to mask in logs.
    pub fn secrets(&self) -> Vec<String> {
        let mut v = vec![self.secret.clone()];
        v.retain(|s| s.len() >= 4);
        v
    }
}

/// `kafka/*.kafka.toml` files under the collection root.
pub fn list_profiles(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root.join("kafka")) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".kafka.toml"))
        })
        .collect();
    out.sort();
    out
}

/// Profile name from its file name.
pub fn profile_name(p: &Path) -> String {
    p.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .trim_end_matches(".kafka.toml")
        .to_owned()
}

/// Where a consume starts, as chosen in the form.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Start {
    /// First retained message.
    Earliest,
    /// Only new messages.
    #[default]
    Latest,
    /// A given offset.
    Offset,
    /// A given time.
    Time,
}

impl Start {
    /// All choices in display order.
    pub const ALL: [Start; 4] = [Start::Earliest, Start::Latest, Start::Offset, Start::Time];

    /// Button caption.
    pub fn name(self) -> &'static str {
        match self {
            Start::Earliest => "Earliest",
            Start::Latest => "Latest",
            Start::Offset => "Offset",
            Start::Time => "Time",
        }
    }
}

fn digits(v: &str) -> Option<i64> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

/// Epoch milliseconds, or an RFC 3339 time like `2024-05-01T12:00:00Z`.
pub fn parse_time(s: &str) -> Result<i64, String> {
    let s = s.trim();
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    let bad = || format!("`{s}` is not a time (epoch milliseconds or 2024-05-01T12:00:00Z)");
    let (date, rest) = s.split_once(['T', 't', ' ']).ok_or_else(bad)?;
    let mut d = date.split('-');
    let (y, m, day) = (
        d.next().and_then(digits).ok_or_else(bad)?,
        d.next().and_then(digits).ok_or_else(bad)?,
        d.next().and_then(digits).ok_or_else(bad)?,
    );
    if d.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return Err(bad());
    }
    let (time, off) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0)
    } else if let Some(i) = rest.rfind(['+', '-']) {
        let (t, o) = rest.split_at(i);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let (oh, om) = o[1..].split_once(':').ok_or_else(bad)?;
        (
            t,
            sign * (digits(oh).ok_or_else(bad)? * 3600 + digits(om).ok_or_else(bad)? * 60),
        )
    } else {
        (rest, 0)
    };
    let mut t = time.split(':');
    let h = t.next().and_then(digits).ok_or_else(bad)?;
    let mi = t.next().and_then(digits).ok_or_else(bad)?;
    let se = match t.next() {
        Some(v) => digits(v.split('.').next().unwrap_or("")).ok_or_else(bad)?,
        None => 0,
    };
    if h > 23 || mi > 59 || se > 60 {
        return Err(bad());
    }
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok((days * 86_400 + h * 3600 + mi * 60 + se - off) * 1000)
}

/// The consume form.
#[derive(Clone, Debug, Default)]
pub struct ConsumeForm {
    /// Topic.
    pub topic: String,
    /// Start choice.
    pub from: Start,
    /// Offset or time for `Offset` / `Time`.
    pub from_value: String,
    /// Comma separated partitions (all when empty).
    pub partitions: String,
    /// Consumer group (a throwaway group when empty).
    pub group: String,
    /// Key must equal.
    pub key: String,
    /// `name: value` header lines.
    pub headers: String,
    /// JSONPath over the value.
    pub jsonpath: String,
    /// Required value at the JSONPath.
    pub jsonpath_eq: String,
    /// Substring of the value.
    pub contains: String,
    /// Stop after this many seconds.
    pub duration: String,
    /// Decode Schema Registry wire format.
    pub decode: bool,
}

/// A validated consume request.
pub struct ConsumePlan {
    /// Engine spec.
    pub spec: ConsumeSpec,
    /// Filter.
    pub filter: MessageFilter,
    /// Decode with the registry.
    pub decode: bool,
}

impl ConsumeForm {
    /// Validate and map to the engine's types.
    pub fn plan(&self) -> Result<ConsumePlan, String> {
        let topic = self.topic.trim();
        if topic.is_empty() {
            return Err("Pick or type a topic".into());
        }
        let start = match self.from {
            Start::Earliest => StartPosition::Earliest,
            Start::Latest => StartPosition::Latest,
            Start::Offset => StartPosition::Offset(parse_num::<i64>(&self.from_value, "Offset")?),
            Start::Time => StartPosition::Timestamp(parse_time(&self.from_value)?),
        };
        let partitions = self
            .partitions
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| parse_num::<i32>(p, "Partition"))
            .collect::<Result<Vec<_>, _>>()?;
        let secs = match self.duration.trim() {
            "" => 600.0,
            d => parse_num::<f64>(d, "Duration")?,
        };
        if !(secs.is_finite() && secs > 0.0 && secs <= 86_400.0) {
            return Err("Duration must be between 0 and 86400 seconds".into());
        }
        let filter = MessageFilter {
            key_equals: Some(self.key.clone()).filter(|k| !k.is_empty()),
            header_equals: parse_pairs(&self.headers)?,
            jsonpath: match self.jsonpath.trim() {
                "" => None,
                p => Some(
                    JsonPathFilter::new(p, Some(self.jsonpath_eq.trim()).filter(|e| !e.is_empty()))
                        .map_err(|e| format!("{e:#}"))?,
                ),
            },
            contains: Some(self.contains.clone()).filter(|c| !c.is_empty()),
        };
        let group = self.group.trim();
        Ok(ConsumePlan {
            spec: ConsumeSpec {
                destination: topic.to_owned(),
                start,
                partitions: (!partitions.is_empty()).then_some(partitions),
                group: (!group.is_empty()).then(|| group.to_owned()),
                commit: false,
                stop_at_end: false,
                max_duration: Some(Duration::from_secs_f64(secs)),
            },
            filter,
            decode: self.decode,
        })
    }
}

/// How the produce value is written on the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProduceFormat {
    /// The text as typed.
    #[default]
    Text,
    /// JSON, checked before it is sent.
    Json,
    /// Avro, encoded with the subject's latest schema in the Schema Registry.
    Avro,
    /// Protobuf, encoded with the subject's latest schema in the Schema Registry.
    Protobuf,
    /// JSON checked against the subject's JSON Schema and sent in the registry wire format.
    JsonSchema,
}

impl ProduceFormat {
    /// Every choice, in the order of the selector.
    pub const ALL: [ProduceFormat; 5] = [
        ProduceFormat::Text,
        ProduceFormat::Json,
        ProduceFormat::Avro,
        ProduceFormat::Protobuf,
        ProduceFormat::JsonSchema,
    ];

    /// Selector caption.
    pub fn name(self) -> &'static str {
        match self {
            ProduceFormat::Text => "Text",
            ProduceFormat::Json => "JSON",
            ProduceFormat::Avro => "Avro",
            ProduceFormat::Protobuf => "Protobuf",
            ProduceFormat::JsonSchema => "JSON Schema",
        }
    }

    /// The registry schema format this choice needs (`avro`, `protobuf`, `json-schema`).
    pub fn registry_format(self) -> Option<&'static str> {
        match self {
            ProduceFormat::Avro => Some("avro"),
            ProduceFormat::Protobuf => Some("protobuf"),
            ProduceFormat::JsonSchema => Some("json-schema"),
            _ => None,
        }
    }
}

/// Name of a registry schema format as the app words it, with its article.
fn schema_phrase(format: &str) -> (&'static str, &'static str) {
    match format {
        "avro" => ("an", "Avro"),
        "protobuf" => ("a", "Protobuf"),
        _ => ("a", "JSON Schema"),
    }
}

/// The message when a subject holds another schema format than the one chosen.
pub fn schema_mismatch(subject: &str, have: &str, want: &str) -> String {
    let (a1, n1) = schema_phrase(have);
    let (a2, n2) = schema_phrase(want);
    format!(
        "Subject {subject} holds {a1} {n1} schema. Choose {n1}, or pick a subject with {a2} {n2} schema."
    )
}

/// Where a "Watch from now" consume starts: a little before the click, so a message that
/// lands while the listener is still attaching is not missed.
pub fn watch_start(now_ms: u64) -> (Start, String) {
    const SKEW_MS: u64 = 2_000;
    (Start::Time, now_ms.saturating_sub(SKEW_MS).to_string())
}

/// The produce form.
#[derive(Clone, Debug, Default)]
pub struct ProduceForm {
    /// How the value is written.
    pub format: ProduceFormat,
    /// Topic.
    pub topic: String,
    /// Key.
    pub key: String,
    /// Value text.
    pub value: String,
    /// `name: value` header lines.
    pub headers: String,
    /// Partition (broker chooses when empty).
    pub partition: String,
    /// Copies to send.
    pub count: String,
    /// Schema Registry subject to encode the JSON value with (Avro and Protobuf).
    pub subject: String,
}

/// A validated produce request.
pub struct ProducePlan {
    /// Engine spec (the value is replaced by the encoded one when `subject` is set).
    pub spec: ProduceSpec,
    /// Subject to encode with.
    pub subject: Option<String>,
    /// The JSON to encode.
    pub json: Option<Value>,
    /// The schema format the subject must hold (`avro`, `protobuf`).
    pub expect: Option<&'static str>,
}

/// Most copies one press of Produce may send.
pub const MAX_COUNT: u32 = 100_000;

impl ProduceForm {
    /// Validate and map to the engine's types.
    pub fn plan(&self) -> Result<ProducePlan, String> {
        let topic = self.topic.trim();
        if topic.is_empty() {
            return Err("Pick or type a topic".into());
        }
        let count = match self.count.trim() {
            "" => 1,
            c => parse_num::<u32>(c, "Count")?,
        };
        if count == 0 || count > MAX_COUNT {
            return Err(format!("Count must be between 1 and {MAX_COUNT}"));
        }
        let partition = match self.partition.trim() {
            "" => None,
            p => Some(parse_num::<i32>(p, "Partition")?),
        };
        let expect = self.format.registry_format();
        let subject = match expect {
            Some(_) => Some(self.subject.trim().to_owned()).filter(|s| !s.is_empty()),
            None => None,
        };
        if expect.is_some() && subject.is_none() {
            return Err(format!(
                "Enter the Schema Registry subject to produce {}",
                self.format.name()
            ));
        }
        let json = match self.format {
            ProduceFormat::Text => None,
            _ => Some(
                serde_json::from_str::<Value>(&self.value)
                    .map_err(|e| format!("The value is not valid JSON: {e}"))?,
            ),
        };
        // Plain JSON goes out as typed; only a schema format re-encodes it.
        let json = json.filter(|_| subject.is_some());
        Ok(ProducePlan {
            spec: ProduceSpec {
                destination: topic.to_owned(),
                key: (!self.key.is_empty()).then(|| self.key.clone().into_bytes()),
                value: Some(self.value.clone().into_bytes()),
                headers: parse_pairs(&self.headers)?
                    .into_iter()
                    .map(|(k, v)| (k, v.into_bytes()))
                    .collect(),
                partition,
                count,
            },
            subject,
            json,
            expect,
        })
    }
}

/// A log line for a record rendered by the consume pipeline.
pub fn line_from_record(v: &Value) -> Line {
    let mut body = v.clone();
    if let Some(o) = body.as_object_mut() {
        for k in ["topic", "partition", "offset", "timestamp"] {
            o.remove(k);
        }
    }
    let mut l = Line::new(
        Dir::Received,
        format!("p{}@{}", v["partition"], v["offset"]),
        body.to_string(),
    );
    if let Some(ts) = v["timestamp"].as_u64() {
        l.ts_ms = ts;
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_builds_profiles() {
        assert!(Form::default().profile().is_err());
        let f = Form {
            brokers: " b1:9092,b2:9092 ".into(),
            tls: true,
            sasl: Sasl::Scram512,
            username: "u".into(),
            secret: "p4ssw0rd".into(),
            registry: "http://r:8081".into(),
            ..Form::default()
        };
        let p = f.profile().unwrap();
        assert_eq!(p.brokers, "b1:9092,b2:9092");
        assert_eq!(p.security_protocol(), "SASL_SSL");
        assert!(p.registry.is_some());
        assert!(f.secrets().contains(&"p4ssw0rd".to_owned()));
        let mut g = f.clone();
        g.username.clear();
        assert!(g.profile().is_err());
        g.sasl = Sasl::OAuth;
        g.secret.clear();
        assert!(g.profile().is_err());
        let plain = Form {
            brokers: "h:1".into(),
            ..Form::default()
        };
        assert_eq!(plain.profile().unwrap().security_protocol(), "PLAINTEXT");
    }

    #[test]
    fn profiles_are_listed_from_the_collection() {
        let dir = tempfile::tempdir().unwrap();
        let k = dir.path().join("kafka");
        std::fs::create_dir_all(&k).unwrap();
        std::fs::write(k.join("dev.kafka.toml"), "brokers = \"h:1\"\n").unwrap();
        std::fs::write(k.join("notes.txt"), "x").unwrap();
        let l = list_profiles(dir.path());
        assert_eq!(l.len(), 1);
        assert_eq!(profile_name(&l[0]), "dev");
        assert!(KafkaProfile::load(&l[0]).is_ok());
    }

    #[test]
    fn times_parse() {
        assert_eq!(parse_time("1700000000000").unwrap(), 1_700_000_000_000);
        assert_eq!(parse_time("1970-01-01T00:00:01Z").unwrap(), 1000);
        assert_eq!(parse_time("1970-01-01T01:00:00+01:00").unwrap(), 0);
        assert_eq!(
            parse_time("2024-05-01T12:00:00Z").unwrap(),
            1_714_564_800_000
        );
        assert!(parse_time("yesterday").is_err());
        assert!(parse_time("2024-13-01T00:00:00Z").is_err());
    }

    #[test]
    fn consume_form_maps_to_spec_and_filter() {
        let f = ConsumeForm {
            topic: "orders".into(),
            from: Start::Offset,
            from_value: "42".into(),
            partitions: "0, 2".into(),
            key: "k1".into(),
            headers: "trace: abc".into(),
            jsonpath: "$.id".into(),
            jsonpath_eq: "7".into(),
            contains: "x".into(),
            duration: "30".into(),
            ..ConsumeForm::default()
        };
        let p = f.plan().unwrap();
        assert_eq!(p.spec.start, StartPosition::Offset(42));
        assert_eq!(p.spec.partitions, Some(vec![0, 2]));
        assert_eq!(p.spec.max_duration, Some(Duration::from_secs(30)));
        assert!(!p.spec.commit);
        assert_eq!(p.filter.key_equals.as_deref(), Some("k1"));
        assert_eq!(p.filter.header_equals, vec![("trace".into(), "abc".into())]);
        assert!(p.filter.jsonpath.is_some() && p.filter.contains.is_some());

        let mut bad = f.clone();
        bad.jsonpath = "$[".into();
        assert!(bad.plan().is_err());
        bad = f.clone();
        bad.topic.clear();
        assert!(bad.plan().is_err());
        bad = f.clone();
        bad.from = Start::Time;
        bad.from_value = "nope".into();
        assert!(bad.plan().is_err());
        bad = f;
        bad.partitions = "a".into();
        assert!(bad.plan().is_err());
    }

    #[test]
    fn produce_form_maps_to_spec() {
        let f = ProduceForm {
            format: ProduceFormat::Avro,
            topic: "t".into(),
            key: "k".into(),
            value: "{\"a\":1}".into(),
            headers: "h: v".into(),
            partition: "1".into(),
            count: "3".into(),
            subject: "t-value".into(),
        };
        let p = f.plan().unwrap();
        assert_eq!(p.spec.count, 3);
        assert_eq!(p.spec.partition, Some(1));
        assert_eq!(p.spec.key.as_deref(), Some(b"k".as_slice()));
        assert_eq!(p.spec.headers, vec![("h".into(), b"v".to_vec())]);
        assert_eq!(p.subject.as_deref(), Some("t-value"));
        assert!(p.json.is_some());
        let mut bad = f.clone();
        bad.value = "not json".into();
        assert!(bad.plan().is_err(), "a schema format needs a JSON value");
        bad = f.clone();
        bad.subject = " ".into();
        assert!(bad.plan().is_err(), "Avro needs a subject");
        assert_eq!(p.expect, Some("avro"));
        bad = f.clone();
        bad.count = "0".into();
        assert!(bad.plan().is_err());
        bad = f;
        bad.count = "100001".into();
        assert!(bad.plan().is_err());
    }

    #[test]
    fn text_and_json_never_touch_the_registry() {
        let mut f = ProduceForm {
            topic: "t".into(),
            value: "plain words".into(),
            subject: "t-value".into(),
            ..ProduceForm::default()
        };
        let p = f.plan().unwrap();
        assert!(p.subject.is_none() && p.json.is_none() && p.expect.is_none());
        assert_eq!(p.spec.value.as_deref(), Some(b"plain words".as_slice()));
        f.format = ProduceFormat::Json;
        assert!(f.plan().is_err(), "JSON must parse");
        f.value = "{\"a\":1}".into();
        let p = f.plan().unwrap();
        assert!(p.subject.is_none() && p.json.is_none());
        assert_eq!(p.spec.value.as_deref(), Some(b"{\"a\":1}".as_slice()));
    }

    #[test]
    fn json_schema_is_a_registry_format() {
        let f = ProduceForm {
            format: ProduceFormat::JsonSchema,
            topic: "t".into(),
            value: "{\"id\":1}".into(),
            subject: "t-value".into(),
            ..ProduceForm::default()
        };
        let p = f.plan().unwrap();
        assert_eq!(p.expect, Some("json-schema"));
        assert!(p.json.is_some());
        let mut bad = f;
        bad.subject.clear();
        assert!(bad.plan().is_err());
    }

    #[test]
    fn a_wrong_subject_is_explained_in_plain_words() {
        assert_eq!(
            schema_mismatch("orders-value", "avro", "protobuf"),
            "Subject orders-value holds an Avro schema. Choose Avro, or pick a subject with a Protobuf schema."
        );
        assert!(schema_mismatch("s", "json-schema", "avro").contains("a JSON Schema schema"));
    }

    #[test]
    fn watch_starts_a_little_before_the_click() {
        let (from, value) = watch_start(1_700_000_010_000);
        assert_eq!(from, Start::Time);
        assert_eq!(parse_time(&value).unwrap(), 1_700_000_008_000);
        assert_eq!(watch_start(500).1, "0", "never before zero");
    }

    #[test]
    fn protobuf_expects_a_protobuf_schema() {
        let f = ProduceForm {
            format: ProduceFormat::Protobuf,
            topic: "t".into(),
            value: "{\"id\":1}".into(),
            subject: "t-value".into(),
            ..ProduceForm::default()
        };
        assert_eq!(f.plan().unwrap().expect, Some("protobuf"));
        assert_eq!(ProduceFormat::ALL.len(), 5);
    }

    #[test]
    fn sasl_keys_round_trip() {
        for m in Sasl::ALL {
            assert_eq!(Sasl::from_key(m.key()), m);
        }
        assert_eq!(Sasl::from_key("SCRAM-SHA-512"), Sasl::Scram512);
        assert_eq!(Sasl::from_key("gssapi"), Sasl::None);
    }

    #[test]
    fn variables_resolve_at_connect_time() {
        let mut f = Form {
            brokers: "{{kafka_brokers}}".into(),
            sasl: Sasl::Plain,
            username: "{{kafka_user}}".into(),
            secret: "{{kafka_pass}}".into(),
            client_id: "{{who}}".into(),
            ..Form::default()
        };
        f.resolve(&|t| {
            t.replace("{{kafka_brokers}}", "b1:9092,b2:9092")
                .replace("{{kafka_user}}", "svc")
                .replace("{{kafka_pass}}", "hunter22")
                .replace("{{who}}", "ci")
        });
        let p = f.profile().unwrap();
        assert_eq!(p.brokers, "b1:9092,b2:9092");
        assert_eq!(p.client_id.as_deref(), Some("ci"));
        let sasl = p.sasl.unwrap();
        assert_eq!(sasl.username.as_deref(), Some("svc"));
        assert_eq!(sasl.password.as_deref(), Some("hunter22"));
        assert_eq!(f.secrets(), vec!["hunter22".to_owned()]);
    }

    #[test]
    fn records_become_log_lines() {
        let v = serde_json::json!({"topic":"t","partition":1,"offset":9,"timestamp":1700000000000u64,"key":"k","value":{"a":1}});
        let l = line_from_record(&v);
        assert_eq!(l.label, "p1@9");
        assert_eq!(l.ts_ms, 1_700_000_000_000);
        assert!(l.body.contains("\"a\":1"));
    }
}
