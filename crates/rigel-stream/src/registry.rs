//! Confluent Schema Registry client and wire-format codecs (Avro, Protobuf, JSON Schema).
//!
//! Wire format: magic byte `0`, 4-byte big-endian schema id, then the payload.
//! Protobuf payloads additionally carry a zigzag-varint message-index path.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use apache_avro::reader::datum::GenericDatumReader;
use apache_avro::writer::datum::GenericDatumWriter;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor};
use protox::file::{ChainFileResolver, File, FileResolver, GoogleFileResolver};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Connection details for a Schema Registry.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct RegistryConfig {
    /// Base URL, e.g. `http://localhost:8081`.
    pub url: String,
    /// Basic-auth user.
    #[serde(default)]
    pub username: Option<String>,
    /// Basic-auth password.
    #[serde(default)]
    pub password: Option<String>,
    /// Environment variable holding the password.
    #[serde(default)]
    pub password_env: Option<String>,
    /// Name of the secret holding the password (see `KafkaProfile::fill_named_secrets`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_var: Option<String>,
    /// Bearer token (takes precedence over basic auth).
    #[serde(default)]
    pub bearer_token: Option<String>,
    /// Environment variable holding the bearer token.
    #[serde(default)]
    pub bearer_token_env: Option<String>,
    /// Name of the secret holding the bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token_var: Option<String>,
    /// Whole-request timeout in milliseconds (default 10000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl std::fmt::Debug for RegistryConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryConfig")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &crate::config::redact(&self.password))
            .field("password_env", &self.password_env)
            .field("password_var", &self.password_var)
            .field("bearer_token", &crate::config::redact(&self.bearer_token))
            .field("bearer_token_env", &self.bearer_token_env)
            .field("bearer_token_var", &self.bearer_token_var)
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// Largest registry response body we accept.
const MAX_BODY: usize = 4 * 1024 * 1024;
/// Most schema files fetched while resolving one Protobuf schema's references.
const MAX_REFS: usize = 64;
/// How long a failed lookup is remembered, so hostile ids cannot flood the registry.
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const NEGATIVE_MAX: usize = 1024;
/// Cap on a single Avro allocation while decoding (library default is 512 MB).
const AVRO_MAX_ALLOC: usize = 16 * 1024 * 1024;

/// A parsed, ready-to-use schema.
pub enum SchemaKind {
    /// Avro schema.
    Avro(apache_avro::Schema),
    /// Protobuf descriptors; `main` is the file the registry stored.
    Protobuf {
        /// All compiled files (including references).
        pool: DescriptorPool,
        /// Name of the registered file inside `pool`.
        main: String,
    },
    /// JSON Schema (payload is plain JSON; the schema text is kept for display).
    Json(String),
}

/// A schema fetched from the registry.
pub struct RegisteredSchema {
    /// Registry-global id.
    pub id: i32,
    /// Parsed form.
    pub kind: SchemaKind,
}

impl RegisteredSchema {
    /// Format name: `avro`, `protobuf` or `json-schema`.
    pub fn format(&self) -> &'static str {
        match self.kind {
            SchemaKind::Avro(_) => "avro",
            SchemaKind::Protobuf { .. } => "protobuf",
            SchemaKind::Json(_) => "json-schema",
        }
    }
}

/// A decoded wire-format value.
#[derive(Debug, Clone)]
pub struct Decoded {
    /// Schema id from the header.
    pub schema_id: i32,
    /// `avro`, `protobuf` or `json-schema`.
    pub format: &'static str,
    /// The value as JSON.
    pub json: Value,
}

/// Registry client with an id and subject cache.
pub struct SchemaRegistry {
    cfg: RegistryConfig,
    bearer: Option<String>,
    password: Option<String>,
    http: reqwest::Client,
    failed: Mutex<HashMap<i32, (Instant, String)>>,
    by_id: Mutex<HashMap<i32, Arc<RegisteredSchema>>>,
    by_subject: Mutex<HashMap<String, Arc<RegisteredSchema>>>,
}

#[derive(Deserialize)]
struct SchemaResponse {
    #[serde(default)]
    id: Option<i32>,
    #[serde(default, rename = "schemaType")]
    schema_type: Option<String>,
    schema: String,
    #[serde(default)]
    references: Vec<Reference>,
}

#[derive(Deserialize)]
struct Reference {
    name: String,
    subject: String,
    version: i64,
}

impl SchemaRegistry {
    /// Builds a client; secrets are resolved from the `*_env` fields when set.
    pub fn new(cfg: RegistryConfig) -> Result<Self> {
        static AVRO_LIMIT: Once = Once::new();
        AVRO_LIMIT.call_once(|| {
            apache_avro::util::max_allocation_bytes(AVRO_MAX_ALLOC);
        });
        let bearer = env_secret(&cfg.bearer_token, &cfg.bearer_token_env, "bearer_token_env")?;
        let password = env_secret(&cfg.password, &cfg.password_env, "password_env")?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(
                cfg.timeout_ms
                    .map_or(Duration::from_secs(10), Duration::from_millis),
            )
            .build()
            .context("building registry HTTP client")?;
        Ok(Self {
            cfg,
            bearer,
            password,
            http,
            failed: Mutex::default(),
            by_id: Mutex::default(),
            by_subject: Mutex::default(),
        })
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let url = format!("{}{}", self.cfg.url.trim_end_matches('/'), path);
        let mut rb = self
            .http
            .get(url)
            .header("Accept", "application/vnd.schemaregistry.v1+json");
        if let Some(t) = &self.bearer {
            return rb.bearer_auth(t);
        }
        if let Some(user) = &self.cfg.username {
            rb = rb.basic_auth(user, self.password.as_deref());
        }
        rb
    }

    async fn fetch_json(&self, path: &str) -> Result<SchemaResponse> {
        let resp = self
            .get(path)
            .send()
            .await
            .with_context(|| format!("schema registry request {path}"))?;
        let status = resp.status();
        if !status.is_success() {
            // Only a short prefix of the error body is kept (it ends up in every decode error).
            let body = read_capped(resp, 512).await.unwrap_or_default();
            let text = String::from_utf8_lossy(&body);
            let text: String = text.chars().take(200).collect();
            bail!("schema registry {path}: HTTP {status}: {text}");
        }
        let body = read_capped(resp, MAX_BODY)
            .await
            .context("reading registry response")?;
        serde_json::from_slice(&body).context("decoding registry response")
    }

    /// Fetches (and caches) a schema by id.
    pub async fn schema_by_id(&self, id: i32) -> Result<Arc<RegisteredSchema>> {
        if let Some(s) = lock(&self.by_id).get(&id) {
            return Ok(s.clone());
        }
        if let Some((at, msg)) = lock(&self.failed).get(&id)
            && at.elapsed() < NEGATIVE_TTL
        {
            bail!("{msg}");
        }
        let fetched = async {
            let resp = self.fetch_json(&format!("/schemas/ids/{id}")).await?;
            self.build(id, resp).await
        }
        .await;
        match fetched {
            Ok(schema) => {
                let schema = Arc::new(schema);
                lock(&self.by_id).insert(id, schema.clone());
                Ok(schema)
            }
            Err(e) => {
                let mut failed = lock(&self.failed);
                if failed.len() >= NEGATIVE_MAX {
                    failed.retain(|_, (at, _)| at.elapsed() < NEGATIVE_TTL);
                    if failed.len() >= NEGATIVE_MAX {
                        failed.clear();
                    }
                }
                failed.insert(id, (Instant::now(), format!("{e:#}")));
                Err(e)
            }
        }
    }

    /// Fetches (and caches) the latest schema registered under `subject`.
    pub async fn latest_for_subject(&self, subject: &str) -> Result<Arc<RegisteredSchema>> {
        if let Some(s) = lock(&self.by_subject).get(subject) {
            return Ok(s.clone());
        }
        let resp = self
            .fetch_json(&format!(
                "/subjects/{}/versions/latest",
                encode_segment(subject)?
            ))
            .await?;
        let id = resp
            .id
            .ok_or_else(|| anyhow!("registry response for subject {subject} has no id"))?;
        let schema = Arc::new(self.build(id, resp).await?);
        lock(&self.by_id).insert(id, schema.clone());
        lock(&self.by_subject).insert(subject.to_string(), schema.clone());
        Ok(schema)
    }

    async fn build(&self, id: i32, resp: SchemaResponse) -> Result<RegisteredSchema> {
        let kind = match resp.schema_type.as_deref().unwrap_or("AVRO") {
            "AVRO" => SchemaKind::Avro(
                apache_avro::Schema::parse_str(&resp.schema).context("parsing Avro schema")?,
            ),
            "JSON" => SchemaKind::Json(resp.schema),
            "PROTOBUF" => {
                let mut files = HashMap::new();
                self.collect_refs(&resp.references, &mut files).await?;
                let (pool, main) = compile_proto(&resp.schema, files)?;
                SchemaKind::Protobuf { pool, main }
            }
            other => bail!("unsupported schema type {other}"),
        };
        Ok(RegisteredSchema { id, kind })
    }

    async fn collect_refs(
        &self,
        refs: &[Reference],
        files: &mut HashMap<String, String>,
    ) -> Result<()> {
        let mut stack: Vec<(String, String, i64)> = refs
            .iter()
            .map(|r| (r.name.clone(), r.subject.clone(), r.version))
            .collect();
        let mut fetched = 0usize;
        while let Some((name, subject, version)) = stack.pop() {
            if files.contains_key(&name) {
                continue;
            }
            if fetched >= MAX_REFS {
                bail!("schema has more than {MAX_REFS} references");
            }
            fetched += 1;
            let r = self
                .fetch_json(&format!(
                    "/subjects/{}/versions/{version}",
                    encode_segment(&subject)?
                ))
                .await?;
            stack.extend(
                r.references
                    .iter()
                    .map(|x| (x.name.clone(), x.subject.clone(), x.version)),
            );
            files.insert(name, r.schema);
        }
        Ok(())
    }

    /// Decodes Confluent wire-format bytes to JSON, fetching the schema as needed.
    pub async fn decode(&self, bytes: &[u8]) -> Result<Decoded> {
        let (id, body) = split_header(bytes)?;
        let schema = self.schema_by_id(id).await?;
        let json = decode_body(&schema, body)?;
        Ok(Decoded {
            schema_id: id,
            format: schema.format(),
            json,
        })
    }

    /// Encodes JSON with the latest schema for `subject` into wire format.
    /// `message` selects a Protobuf message by full name (default: the first).
    pub async fn encode(
        &self,
        subject: &str,
        json: &Value,
        message: Option<&str>,
    ) -> Result<Vec<u8>> {
        let schema = self.latest_for_subject(subject).await?;
        encode_with(&schema, json, message)
    }

    /// Encodes JSON with a specific schema id.
    pub async fn encode_with_id(
        &self,
        id: i32,
        json: &Value,
        message: Option<&str>,
    ) -> Result<Vec<u8>> {
        let schema = self.schema_by_id(id).await?;
        encode_with(&schema, json, message)
    }
}

/// Resolves a secret from its literal value or environment variable; a named but
/// unset variable is an error rather than silently dropping authentication.
fn env_secret(value: &Option<String>, env: &Option<String>, field: &str) -> Result<Option<String>> {
    if let Some(v) = value {
        return Ok(Some(v.clone()));
    }
    match env {
        Some(name) => match std::env::var(name) {
            Ok(v) => Ok(Some(v)),
            Err(_) => bail!("registry {field} names environment variable {name}, which is not set"),
        },
        None => Ok(None),
    }
}

/// Reads a response body, failing once it exceeds `cap` bytes.
async fn read_capped(mut resp: reqwest::Response, cap: usize) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|l| l > cap as u64) {
        bail!("registry response larger than {cap} bytes");
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > cap {
            bail!("registry response larger than {cap} bytes");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Percent-encodes one URL path segment (so a subject cannot add `/` or `..`).
fn encode_segment(s: &str) -> Result<String> {
    // URL parsers resolve `.` / `..` (even as %2E) as path navigation: refuse them.
    if s.is_empty() || s.bytes().all(|b| b == b'.') {
        bail!("invalid subject name `{s}`");
    }
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Splits the 5-byte header, returning the schema id and the remaining payload.
pub fn split_header(bytes: &[u8]) -> Result<(i32, &[u8])> {
    if bytes.len() < 5 || bytes[0] != 0 {
        bail!("not Confluent wire format (missing magic byte 0)");
    }
    let id = i32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    Ok((id, &bytes[5..]))
}

/// True when `bytes` starts like a Confluent wire-format message.
pub fn looks_like_wire_format(bytes: &[u8]) -> bool {
    bytes.len() >= 5 && bytes[0] == 0
}

fn decode_body(schema: &RegisteredSchema, body: &[u8]) -> Result<Value> {
    match &schema.kind {
        SchemaKind::Avro(s) => {
            let mut rd = body;
            let v = GenericDatumReader::builder(s)
                .build()
                .and_then(|r| r.read_value(&mut rd))
                .context("decoding Avro")?;
            Value::try_from(v).map_err(|e| anyhow!("Avro to JSON: {e}"))
        }
        SchemaKind::Json(_) => serde_json::from_slice(body).context("decoding JSON Schema payload"),
        SchemaKind::Protobuf { pool, main } => {
            let (path, rest) = read_message_indexes(body)?;
            let desc = descriptor_for_path(pool, main, &path)?;
            let msg = DynamicMessage::decode(desc, rest).context("decoding Protobuf")?;
            serde_json::to_value(&msg).context("Protobuf to JSON")
        }
    }
}

fn encode_with(schema: &RegisteredSchema, json: &Value, message: Option<&str>) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(64);
    out.push(0);
    out.extend_from_slice(&schema.id.to_be_bytes());
    match &schema.kind {
        SchemaKind::Avro(s) => {
            let v = apache_avro::types::Value::try_from(json.clone())
                .map_err(|e| anyhow!("JSON to Avro: {e}"))?
                .resolve(s)
                .context("value does not match the Avro schema")?;
            out.extend(
                GenericDatumWriter::builder(s)
                    .build()
                    .and_then(|w| w.write_value_to_vec(v))
                    .context("encoding Avro")?,
            );
        }
        SchemaKind::Json(_) => out.extend(serde_json::to_vec(json)?),
        SchemaKind::Protobuf { pool, main } => {
            let (path, desc) = pick_message(pool, main, message)?;
            let msg = DynamicMessage::deserialize(desc, json)
                .map_err(|e| anyhow!("JSON does not match the Protobuf message: {e}"))?;
            write_message_indexes(&path, &mut out);
            prost_reflect::prost::Message::encode(&msg, &mut out).context("encoding Protobuf")?;
        }
    }
    Ok(out)
}

fn zigzag_decode(n: u64) -> i64 {
    ((n >> 1) as i64) ^ -((n & 1) as i64)
}

fn read_varint(buf: &mut &[u8]) -> Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = buf
            .split_first()
            .ok_or_else(|| anyhow!("truncated varint"))?;
        *buf = rest;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    bail!("varint too long")
}

fn write_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Deepest nested-message path accepted from the wire.
const MAX_INDEX_DEPTH: u64 = 64;

fn read_message_indexes(body: &[u8]) -> Result<(Vec<usize>, &[u8])> {
    let mut rest = body;
    let count = zigzag_decode(read_varint(&mut rest)?);
    if count < 0 {
        bail!("negative message index count");
    }
    if count == 0 {
        return Ok((vec![0], rest));
    }
    // Every index takes at least one byte; the count is untrusted, so never allocate from it.
    if count as u64 > MAX_INDEX_DEPTH || count as u64 > rest.len() as u64 {
        bail!("invalid Protobuf message index count {count}");
    }
    let mut path = Vec::new();
    for _ in 0..count {
        let i = zigzag_decode(read_varint(&mut rest)?);
        if !(0..=i64::from(u32::MAX)).contains(&i) {
            bail!("message index {i} out of range");
        }
        path.push(i as usize);
    }
    Ok((path, rest))
}

fn write_message_indexes(path: &[usize], out: &mut Vec<u8>) {
    if path == [0] {
        out.push(0); // shortcut for the first message
        return;
    }
    write_varint((path.len() as u64) << 1, out);
    for &i in path {
        write_varint((i as u64) << 1, out);
    }
}

fn descriptor_for_path(
    pool: &DescriptorPool,
    main: &str,
    path: &[usize],
) -> Result<MessageDescriptor> {
    let file = pool
        .get_file_by_name(main)
        .ok_or_else(|| anyhow!("schema file {main} missing from pool"))?;
    let mut desc = file
        .messages()
        .nth(
            *path
                .first()
                .ok_or_else(|| anyhow!("empty message index path"))?,
        )
        .ok_or_else(|| anyhow!("message index {} out of range", path[0]))?;
    for &i in &path[1..] {
        let next = desc
            .child_messages()
            .nth(i)
            .ok_or_else(|| anyhow!("nested message index {i} out of range"))?;
        desc = next;
    }
    Ok(desc)
}

fn pick_message(
    pool: &DescriptorPool,
    main: &str,
    name: Option<&str>,
) -> Result<(Vec<usize>, MessageDescriptor)> {
    let file = pool
        .get_file_by_name(main)
        .ok_or_else(|| anyhow!("schema file {main} missing from pool"))?;
    let Some(name) = name else {
        let first = file
            .messages()
            .next()
            .ok_or_else(|| anyhow!("Protobuf schema defines no messages"))?;
        return Ok((vec![0], first));
    };
    fn walk(d: MessageDescriptor, name: &str, path: &mut Vec<usize>) -> Option<MessageDescriptor> {
        if d.full_name() == name || d.name() == name {
            return Some(d);
        }
        for (i, c) in d.child_messages().enumerate() {
            path.push(i);
            if let Some(f) = walk(c, name, path) {
                return Some(f);
            }
            path.pop();
        }
        None
    }
    for (i, top) in file.messages().enumerate() {
        let mut path = vec![i];
        if let Some(d) = walk(top, name, &mut path) {
            return Ok((path, d));
        }
    }
    bail!("message {name} not found in the registered Protobuf schema")
}

struct MapResolver(HashMap<String, String>);

impl FileResolver for MapResolver {
    fn open_file(&self, name: &str) -> Result<File, protox::Error> {
        match self.0.get(name) {
            Some(src) => File::from_source(name, src),
            None => Err(protox::Error::file_not_found(name)),
        }
    }
}

const MAIN_PROTO: &str = "__registry_main__.proto";

/// Compiles `.proto` source (plus referenced files by import name) into a descriptor pool.
pub fn compile_proto(
    source: &str,
    mut references: HashMap<String, String>,
) -> Result<(DescriptorPool, String)> {
    references.insert(MAIN_PROTO.to_string(), source.to_string());
    let mut chain = ChainFileResolver::new();
    chain.add(MapResolver(references));
    chain.add(GoogleFileResolver::new());
    let mut compiler = protox::Compiler::with_file_resolver(chain);
    compiler.include_imports(true);
    compiler
        .open_file(MAIN_PROTO)
        .map_err(|e| anyhow!("compiling Protobuf schema: {e}"))?;
    Ok((compiler.descriptor_pool(), MAIN_PROTO.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const AVRO: &str = r#"{"type":"record","name":"User","fields":[{"name":"id","type":"long"},{"name":"name","type":"string"},{"name":"email","type":["null","string"],"default":null}]}"#;
    const PROTO: &str = r#"syntax = "proto3"; package demo; message Ping { string who = 1; int32 n = 2; } message Other { bool x = 1; }"#;

    async fn server() -> MockServer {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"schema": AVRO})),
            )
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"schemaType":"PROTOBUF","schema": PROTO})),
            )
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"schemaType":"JSON","schema":"{\"type\":\"object\"}"}),
            ))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/users-value/versions/latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"subject":"users-value","version":1,"id":1,"schema": AVRO}),
            ))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/ping-value/versions/latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"subject":"ping-value","version":1,"id":2,"schemaType":"PROTOBUF","schema": PROTO}),
            ))
            .mount(&s)
            .await;
        s
    }

    fn reg(url: &str) -> SchemaRegistry {
        SchemaRegistry::new(RegistryConfig {
            url: url.into(),
            ..Default::default()
        })
        .unwrap()
    }

    #[tokio::test]
    async fn avro_round_trip() {
        let s = server().await;
        let r = reg(&s.uri());
        let json = serde_json::json!({"id": 7, "name": "ada", "email": "a@x.io"});
        let bytes = r.encode("users-value", &json, None).await.unwrap();
        assert_eq!(&bytes[..5], &[0, 0, 0, 0, 1]);
        let d = r.decode(&bytes).await.unwrap();
        assert_eq!(d.schema_id, 1);
        assert_eq!(d.format, "avro");
        assert_eq!(d.json["id"], 7);
        assert_eq!(d.json["name"], "ada");
        assert_eq!(d.json["email"], "a@x.io");
    }

    #[tokio::test]
    async fn protobuf_round_trip_default_and_named_message() {
        let s = server().await;
        let r = reg(&s.uri());
        let json = serde_json::json!({"who": "me", "n": 3});
        let bytes = r.encode("ping-value", &json, None).await.unwrap();
        assert_eq!(&bytes[..6], &[0, 0, 0, 0, 2, 0]); // header + [0] shortcut
        let d = r.decode(&bytes).await.unwrap();
        assert_eq!(d.format, "protobuf");
        assert_eq!(d.json, json);

        // Second top-level message uses an explicit index path [1].
        let other = serde_json::json!({"x": true});
        let bytes = r
            .encode("ping-value", &other, Some("demo.Other"))
            .await
            .unwrap();
        assert_eq!(&bytes[5..7], &[2, 2]); // path [1]: count=1, index=1 (zigzag)
        let d = r.decode(&bytes).await.unwrap();
        assert_eq!(d.json, other);
    }

    #[tokio::test]
    async fn json_schema_decode_and_cache() {
        let s = server().await;
        let r = reg(&s.uri());
        let mut bytes = vec![0, 0, 0, 0, 3];
        bytes.extend_from_slice(br#"{"a":1}"#);
        let d = r.decode(&bytes).await.unwrap();
        assert_eq!(d.format, "json-schema");
        assert_eq!(d.json["a"], 1);
        r.decode(&bytes).await.unwrap();
        let hits = s
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|q| q.url.path() == "/schemas/ids/3")
            .count();
        assert_eq!(hits, 1, "second decode must use the cache");
    }

    #[tokio::test]
    async fn rejects_non_wire_format() {
        let s = server().await;
        let r = reg(&s.uri());
        assert!(r.decode(b"{\"plain\":true}").await.is_err());
        assert!(!looks_like_wire_format(b"{}"));
    }

    #[tokio::test]
    async fn avro_rejects_mismatched_value() {
        let s = server().await;
        let r = reg(&s.uri());
        let bad = serde_json::json!({"id": "not-a-number", "name": "x"});
        assert!(r.encode("users-value", &bad, None).await.is_err());
    }

    #[tokio::test]
    async fn sends_basic_and_bearer_auth() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/1"))
            .and(header("authorization", "Basic dTpw"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"schema": AVRO})),
            )
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/2"))
            .and(header("authorization", "Bearer tok"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"schema": AVRO})),
            )
            .mount(&s)
            .await;
        let basic = SchemaRegistry::new(RegistryConfig {
            url: s.uri(),
            username: Some("u".into()),
            password: Some("p".into()),
            ..Default::default()
        })
        .unwrap();
        basic.schema_by_id(1).await.unwrap();
        let bearer = SchemaRegistry::new(RegistryConfig {
            url: s.uri(),
            bearer_token: Some("tok".into()),
            ..Default::default()
        })
        .unwrap();
        bearer.schema_by_id(2).await.unwrap();
    }

    #[tokio::test]
    async fn protobuf_imports_resolve_via_references() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/9"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "schemaType":"PROTOBUF",
                "schema":"syntax = \"proto3\"; import \"common.proto\"; message Wrap { common.Inner inner = 1; }",
                "references":[{"name":"common.proto","subject":"common","version":1}]
            })))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/common/versions/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "schemaType":"PROTOBUF",
                "schema":"syntax = \"proto3\"; package common; message Inner { string v = 1; }"
            })))
            .mount(&s)
            .await;
        let r = reg(&s.uri());
        let json = serde_json::json!({"inner": {"v": "hi"}});
        let bytes = r.encode_with_id(9, &json, None).await.unwrap();
        assert_eq!(r.decode(&bytes).await.unwrap().json, json);
    }

    #[test]
    fn hostile_message_index_count_is_rejected() {
        // zigzag count 2^46 with almost no bytes after it.
        let bad = [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x20];
        assert!(read_message_indexes(&bad).is_err());
        // count 3 but only one index byte present.
        assert!(read_message_indexes(&[6, 2]).is_err());
        // index beyond u32.
        assert!(read_message_indexes(&[2, 0xfe, 0xff, 0xff, 0xff, 0xff, 0x1f]).is_err());
    }

    #[tokio::test]
    async fn decode_survives_hostile_protobuf_header() {
        let s = server().await;
        let r = reg(&s.uri());
        let mut bytes = vec![0, 0, 0, 0, 2];
        bytes.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x20]);
        assert!(r.decode(&bytes).await.is_err());
    }

    #[tokio::test]
    async fn slow_registry_times_out() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"schema": AVRO}))
                    .set_delay(Duration::from_secs(20)),
            )
            .mount(&s)
            .await;
        let r = SchemaRegistry::new(RegistryConfig {
            url: s.uri(),
            timeout_ms: Some(200),
            ..Default::default()
        })
        .unwrap();
        let t = Instant::now();
        assert!(r.schema_by_id(1).await.is_err());
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn failed_lookups_are_cached() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_string("x".repeat(100_000)))
            .mount(&s)
            .await;
        let r = reg(&s.uri());
        let e1 = r.decode(&[0, 0, 0, 0, 77, 1]).await.unwrap_err();
        let e2 = r.decode(&[0, 0, 0, 0, 77, 1]).await.unwrap_err();
        assert_eq!(s.received_requests().await.unwrap().len(), 1);
        assert!(
            format!("{e1:#}").len() < 400,
            "error text must be truncated"
        );
        assert!(format!("{e2:#}").contains("404"));
    }

    #[tokio::test]
    async fn oversized_registry_body_is_rejected() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"schema": AVRO, "pad": "y".repeat(MAX_BODY + 1)}),
            ))
            .mount(&s)
            .await;
        assert!(reg(&s.uri()).schema_by_id(1).await.is_err());
    }

    #[tokio::test]
    async fn endless_reference_chain_is_bounded() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/schemas/ids/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "schemaType":"PROTOBUF","schema":"syntax = \"proto3\";",
                "references":[{"name":"f0.proto","subject":"s0","version":1}]
            })))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(wiremock::matchers::path_regex(
                r"^/subjects/s\d+/versions/1$",
            ))
            .respond_with(|req: &wiremock::Request| {
                let n: u32 = req.url.path()[11..]
                    .split('/')
                    .next()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(0);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "schemaType":"PROTOBUF","schema":"syntax = \"proto3\";",
                    "references":[{"name":format!("f{}.proto", n + 1),
                                   "subject":format!("s{}", n + 1),"version":1}]
                }))
            })
            .mount(&s)
            .await;
        assert!(reg(&s.uri()).schema_by_id(5).await.is_err());
        assert!(s.received_requests().await.unwrap().len() <= MAX_REFS + 2);
    }

    #[test]
    fn unset_secret_env_is_an_error() {
        let e = SchemaRegistry::new(RegistryConfig {
            url: "http://r".into(),
            username: Some("u".into()),
            password_env: Some("RIGEL_TEST_DEFINITELY_UNSET_VAR".into()),
            ..Default::default()
        });
        assert!(e.is_err());
        let e = SchemaRegistry::new(RegistryConfig {
            url: "http://r".into(),
            bearer_token_env: Some("RIGEL_TEST_DEFINITELY_UNSET_VAR".into()),
            ..Default::default()
        });
        assert!(e.is_err());
    }

    #[tokio::test]
    async fn subject_is_percent_encoded() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&s)
            .await;
        let r = reg(&s.uri());
        let _ = r.latest_for_subject("a/b").await;
        assert!(r.latest_for_subject("..").await.is_err());
        let reqs = s.received_requests().await.unwrap();
        assert_eq!(reqs[0].url.path(), "/subjects/a%2Fb/versions/latest");
        assert_eq!(reqs.len(), 1, "`..` must not reach the registry");
    }

    #[test]
    fn debug_hides_registry_secrets() {
        let c = RegistryConfig {
            url: "http://r".into(),
            password: Some("hunter2".into()),
            bearer_token: Some("tok-secret".into()),
            ..Default::default()
        };
        let d = format!("{c:?}");
        assert!(!d.contains("hunter2") && !d.contains("tok-secret"));
    }

    #[test]
    fn message_index_encoding() {
        let mut out = vec![];
        write_message_indexes(&[0], &mut out);
        assert_eq!(out, [0]);
        let mut out = vec![];
        write_message_indexes(&[1, 2], &mut out);
        assert_eq!(out, [4, 2, 4]);
        assert_eq!(
            read_message_indexes(&[4, 2, 4, 9]).unwrap(),
            (vec![1, 2], &[9u8][..])
        );
        assert_eq!(read_message_indexes(&[0, 9]).unwrap().0, vec![0]);
    }
}
