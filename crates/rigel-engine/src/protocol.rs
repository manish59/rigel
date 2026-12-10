//! Running saved non-HTTP requests (`kind = "websocket" | "grpc" | "kafka" | "message" | "db" ...`).
//!
//! Database, Kafka and message items go through the same backends as `pm.db` and
//! `pm.messages` (the embedder supplies them in [`RunOptions`](crate::RunOptions)). WebSocket,
//! Socket.IO, SSE, graphql-ws and gRPC items go through a [`ProtocolService`].
//!
//! Every item produces a response body that scripts read with `pm.response`:
//! `{ "messages": [...] }` for message-like kinds, `{ "rows": [...] }` for databases, plus
//! kind specific fields (`status` for gRPC). `pm.response.messages` / `pm.response.rows` are
//! shortcuts for those arrays.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rigel_model::{KeyValue, Request, RequestKind};
use rigel_script::VariableScopes;
use serde_json::{Map, Value, json};

use crate::steps::StepSink;

/// Default wait for a message or a collection window when an item sets none.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(10);

/// What the runner hands a [`ProtocolService`]: the item with `{{variables}}` resolved.
#[derive(Debug, Clone)]
pub struct ProtocolCall {
    /// The request, every string already interpolated.
    pub request: Request,
    /// Collection root (for `.proto` files and the like).
    pub base_dir: PathBuf,
    /// Upper bound for the whole call.
    pub timeout: Duration,
}

/// What a [`ProtocolService`] returns.
#[derive(Debug, Clone, Default)]
pub struct ProtocolOutput {
    /// Received messages, in order (JSON values; text frames as `{ "data": ... }`).
    pub items: Vec<Value>,
    /// Extra response fields (gRPC `status`, `headers`, `trailers`; `connected`).
    pub extra: Map<String, Value>,
}

/// Boxed future returned by [`ProtocolService::call`].
pub type ProtocolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ProtocolOutput, String>> + Send + 'a>>;

/// Backend for the WebSocket, Socket.IO, SSE, graphql-ws and gRPC kinds.
pub trait ProtocolService: Send + Sync + std::fmt::Debug {
    /// Run one item. An `Err` is a failed request (connection refused, non-OK gRPC status).
    fn call(&self, call: ProtocolCall) -> ProtocolFuture<'_>;
}

/// Everything the engine needs from [`ExecParams`](crate::single) to run an item.
pub(crate) struct Services {
    pub db: Option<Arc<dyn rigel_script::DbService>>,
    pub messages: Option<Arc<dyn rigel_script::MessageService>>,
    pub protocols: Option<Arc<dyn ProtocolService>>,
    pub steps: Arc<StepSink>,
    pub log: Arc<crate::single::RuntimeLog>,
    pub base_dir: PathBuf,
}

/// The finished item: response body JSON and a one-line summary.
pub(crate) struct Finished {
    pub body: Value,
    pub summary: String,
    pub target: String,
}

/// Interpolate every string of `req` (the items' sections and URL) with `vars`.
pub(crate) fn resolve(req: &Request, vars: &VariableScopes) -> Result<Request, String> {
    let mut v = serde_json::to_value(req).map_err(|e| e.to_string())?;
    walk(&mut v, vars);
    let mut out: Request = serde_json::from_value(v).map_err(|e| e.to_string())?;
    // A database statement is code: never paste variable values into it as text.
    if let (Some(raw), Some(db)) = (req.db.as_ref(), out.db.as_mut()) {
        db.sql = db_statement(&raw.sql, vars)?;
    }
    Ok(out)
}

/// The statement and parameter values of a `[db]` item, resolved exactly as a run resolves
/// them: `{{variables}}` in SQL text refused (see [`db_statement`]), each param interpolated.
/// Callers that own their connection (the desktop query tab) bind these, so a tab Run and a
/// collection run send the same thing.
pub fn db_bind(
    spec: &rigel_model::DbSpec,
    vars: &VariableScopes,
) -> Result<(String, Vec<String>), String> {
    let sql = db_statement(&spec.sql, vars)?;
    let params = spec
        .params
        .iter()
        .map(|p| crate::vars::interpolate(p, vars))
        .collect();
    Ok((sql, params))
}

/// Resolve `{{variables}}` in a `[db]` statement without letting a value change its meaning.
///
/// SQL statements must bind values through `params` (`$1`, `?`, `@P1`): a `{{variable}}`
/// in the SQL text is refused, because pasting a value there is SQL injection. Document
/// statements (`SELECT {json}` for MongoDB, Redis and DynamoDB) get each value escaped as
/// JSON string content, so a value can never close its string or add operators.
pub(crate) fn db_statement(sql: &str, vars: &VariableScopes) -> Result<String, String> {
    if !sql.contains("{{") && !sql.contains("{%") {
        return Ok(sql.to_owned());
    }
    let body = sql
        .trim_start()
        .trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .trim_start();
    if !body.starts_with('{') || sql.contains("{%") {
        return Err(
            "db statement contains {{variables}}: pasting values into SQL allows SQL injection. \
             Use a placeholder ($1, ? or @P1) and list the value in params, \
             for example params = [\"{{id}}\"]"
                .into(),
        );
    }
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(start) = rest.find("{{") {
        let Some(len) = rest[start + 2..].find("}}") else {
            break;
        };
        out.push_str(&rest[..start]);
        let token = &rest[start..start + 2 + len + 2];
        let value = crate::vars::interpolate(token, vars);
        let quoted = serde_json::to_string(&value).map_err(|e| e.to_string())?;
        // The JSON string without its surrounding quotes: safe inside "...".
        out.push_str(&quoted[1..quoted.len() - 1]);
        rest = &rest[start + 2 + len + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn walk(v: &mut Value, vars: &VariableScopes) {
    match v {
        Value::String(s) if s.contains("{{") => *s = crate::vars::interpolate(s, vars),
        Value::Array(a) => a.iter_mut().for_each(|x| walk(x, vars)),
        Value::Object(m) => m.values_mut().for_each(|x| walk(x, vars)),
        _ => {}
    }
}

fn headers_json(h: &[KeyValue]) -> Value {
    let mut m = Map::new();
    for kv in h.iter().filter(|h| h.enabled && !h.key.is_empty()) {
        m.insert(kv.key.clone(), Value::String(kv.value.clone()));
    }
    Value::Object(m)
}

fn ms(t: u64, default: Duration) -> Duration {
    if t == 0 {
        default
    } else {
        Duration::from_millis(t)
    }
}

fn match_json(m: &Option<rigel_model::MessageMatch>) -> Value {
    let Some(m) = m else { return Value::Null };
    let mut o = Map::new();
    if let Some(k) = &m.key {
        o.insert("key".into(), json!(k));
    }
    if let Some(b) = &m.body_contains {
        o.insert("bodyContains".into(), json!(b));
    }
    if let Some(p) = &m.json_path {
        let value = m
            .json_value
            .as_deref()
            .map(|t| serde_json::from_str::<Value>(t).unwrap_or_else(|_| json!(t)))
            .unwrap_or(Value::Null);
        o.insert("json".into(), json!({ "path": p, "value": value }));
    }
    if let Some(name) = &m.header {
        let mut h = Map::new();
        h.insert("name".into(), json!(name));
        if let Some(v) = &m.header_equals {
            h.insert("value".into(), json!(v));
        }
        if let Some(v) = &m.header_contains {
            h.insert("contains".into(), json!(v));
        }
        o.insert("header".into(), Value::Object(h));
    }
    if let Some(r) = &m.key_regex {
        o.insert("keyRegex".into(), json!(r));
    }
    if let Some(r) = &m.body_regex {
        o.insert("bodyRegex".into(), json!(r));
    }
    Value::Object(o)
}

fn is_write(sql: &str) -> bool {
    let first = sql
        .trim_start()
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        first.as_str(),
        "insert" | "update" | "delete" | "create" | "drop" | "alter" | "truncate" | "replace"
    )
}

/// Run `f` on a blocking thread and record it as a step.
async fn blocking_step<T: Send + 'static>(
    sv: &Services,
    kind: &'static str,
    name: &str,
    target: String,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
    describe: impl FnOnce(&T) -> String + Send + 'static,
) -> Result<T, String> {
    let steps = sv.steps.clone();
    let log = sv.log.clone();
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || {
        steps.time(kind, &name, target, &|s| log.scrub(s), f, describe)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()))
}

/// Run a non-HTTP item. `req` must already be resolved with [`resolve`].
pub(crate) async fn run(req: &Request, sv: &Services) -> Result<Finished, String> {
    let target = req.target();
    match req.kind {
        RequestKind::Db => run_db(req, sv, target).await,
        RequestKind::Kafka => run_kafka(req, sv, target).await,
        RequestKind::Message => run_message(req, sv, target).await,
        RequestKind::Mail => run_mail(req, sv, target).await,
        _ => run_protocol(req, sv, target).await,
    }
}

async fn run_protocol(req: &Request, sv: &Services, target: String) -> Result<Finished, String> {
    let svc = sv.protocols.clone().ok_or_else(|| {
        format!(
            "{} items are not available in this runner",
            req.kind.as_str()
        )
    })?;
    let timeout = match req.kind {
        RequestKind::Grpc => req
            .grpc
            .as_ref()
            .map_or(DEFAULT_WAIT, |g| ms(g.timeout_ms, DEFAULT_WAIT)),
        _ => {
            let w = req.websocket.clone().unwrap_or_default();
            Duration::from_secs(u64::from(w.collect_secs.unwrap_or(2))) + DEFAULT_WAIT
        }
    };
    let start = Instant::now();
    let res = svc
        .call(ProtocolCall {
            request: req.clone(),
            base_dir: sv.base_dir.clone(),
            timeout,
        })
        .await;
    sv.steps.record(
        req.kind.as_str(),
        "call",
        sv.log.scrub(&target),
        start,
        res.as_ref()
            .map(|o| format!("{} message(s)", o.items.len()))
            .map_err(Clone::clone),
    );
    let out = res?;
    let n = out.items.len();
    let mut body = Map::new();
    body.insert("kind".into(), json!(req.kind.as_str()));
    body.insert("messages".into(), Value::Array(out.items));
    body.insert("count".into(), json!(n));
    for (k, v) in out.extra {
        body.insert(k, v);
    }
    Ok(Finished {
        body: Value::Object(body),
        summary: format!("{n} message(s)"),
        target,
    })
}

async fn run_db(req: &Request, sv: &Services, target: String) -> Result<Finished, String> {
    let spec = req.db.clone().ok_or("db item has no [db] section")?;
    let svc = sv.db.clone().ok_or(
        "no database connections are available in this runner (add databases/<name>.toml)",
    )?;
    if spec.connection.is_empty() || spec.sql.trim().is_empty() {
        return Err("db item needs a connection and a statement".into());
    }
    let write = is_write(&spec.sql);
    let arg = json!({
        "op": if write { "exec" } else { "query" },
        "conn": spec.connection,
        "sql": spec.sql,
        "params": spec.params,
        "timeout_ms": DEFAULT_WAIT.as_millis() as u64,
    });
    let value = blocking_step(
        sv,
        "db",
        if write { "exec" } else { "query" },
        format!("{}: {}", spec.connection, spec.sql),
        move || svc.call(arg, DEFAULT_WAIT),
        |v| match v {
            Value::Array(a) => format!("{} row(s)", a.len()),
            other => format!("{other} row(s) affected"),
        },
    )
    .await?;
    let (rows, summary, affected) = match value {
        Value::Array(a) => {
            let n = a.len();
            (a, format!("{n} row(s)"), None)
        }
        other => (vec![], format!("{other} row(s) affected"), Some(other)),
    };
    let n = rows.len();
    let mut body = Map::new();
    body.insert("kind".into(), json!("db"));
    body.insert("rows".into(), Value::Array(rows));
    body.insert("count".into(), json!(n));
    if let Some(a) = affected {
        body.insert("affected".into(), a);
    }
    Ok(Finished {
        body: Value::Object(body),
        summary,
        target,
    })
}

fn msg_service(sv: &Services) -> Result<Arc<dyn rigel_script::MessageService>, String> {
    sv.messages.clone().ok_or_else(|| {
        "no message sources are available in this runner (add messaging/<profile>.toml)".to_owned()
    })
}

async fn publish(
    sv: &Services,
    source: String,
    profile: String,
    value: String,
    key: String,
    headers: &[KeyValue],
    inline: Value,
) -> Result<Value, String> {
    let svc = msg_service(sv)?;
    let mut arg = json!({
        "op": "publish",
        "source": source,
        "profile": profile,
        "inline": inline,
        "value": value,
        "headers": headers_json(headers),
    });
    if !key.is_empty() {
        arg["key"] = json!(key);
    }
    blocking_step(
        sv,
        "messages",
        "publish",
        source.clone(),
        move || svc.call(arg, DEFAULT_WAIT),
        |_| "published".into(),
    )
    .await
}

// One argument per wait option; a struct would only be built at the single call site.
#[allow(clippy::too_many_arguments)]
async fn wait_n(
    sv: &Services,
    source: String,
    profile: String,
    from: String,
    filter: Value,
    limit: u32,
    total: Duration,
    inline: Value,
) -> Result<Vec<Value>, String> {
    let svc = msg_service(sv)?;
    let deadline = Instant::now() + total;
    let mut out = Vec::new();
    for _ in 0..limit.max(1) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut arg = json!({
            "op": "wait",
            "source": source,
            "profile": profile,
            "inline": inline,
            "timeout_ms": left.as_millis() as u64,
        });
        if !from.is_empty() {
            arg["from"] = json!(from);
        }
        if !filter.is_null() {
            arg["match"] = filter.clone();
        }
        let svc = svc.clone();
        match blocking_step(
            sv,
            "messages",
            "wait",
            source.clone(),
            move || svc.call(arg, left),
            |_| "matched".into(),
        )
        .await
        {
            Ok(m) => out.push(m),
            Err(e) if out.is_empty() => return Err(e),
            Err(_) => break,
        }
    }
    Ok(out)
}

/// Passes when no message matching `filter` arrives within `window` (`expect = "none"`).
async fn expect_none(
    sv: &Services,
    source: String,
    profile: String,
    from: String,
    filter: Value,
    window: Duration,
    inline: Value,
) -> Result<Value, String> {
    let svc = msg_service(sv)?;
    let mut arg = json!({
        "op": "expect_none",
        "source": source,
        "profile": profile,
        "inline": inline,
        "timeout_ms": window.as_millis() as u64,
    });
    if !from.is_empty() {
        arg["from"] = json!(from);
    }
    if !filter.is_null() {
        arg["match"] = filter;
    }
    blocking_step(
        sv,
        "messages",
        "expect_none",
        source,
        move || svc.call(arg, window),
        |v| {
            let ms = v.get("windowMs").and_then(Value::as_u64).unwrap_or(0);
            format!("no matching message in {ms} ms")
        },
    )
    .await
}

/// Open the sources of every Kafka/message item that expects no message, before the first
/// item runs, so each sees everything sent since the run began (a consumer that attaches
/// only when its own step starts would miss an earlier send). Best effort: an item whose
/// settings do not resolve yet (they depend on a later step) is left to attach on its own,
/// and says so (`listenedBefore` false, plus a run warning).
pub(crate) async fn prelisten(
    items: &[&Request],
    vars: &VariableScopes,
    svc: Arc<dyn rigel_script::MessageService>,
) {
    let mut seen = std::collections::BTreeSet::new();
    let mut calls = Vec::new();
    for req in items {
        // Only message items: resolving other kinds would spend `seq()` and other counters.
        let wants = match req.kind {
            RequestKind::Kafka => req
                .kafka
                .as_ref()
                .and_then(|k| k.consume.as_ref())
                .is_some_and(|c| c.expect.trim() == "none"),
            RequestKind::Message => req
                .message
                .as_ref()
                .and_then(|m| m.wait.as_ref())
                .is_some_and(|w| w.expect.trim() == "none"),
            _ => false,
        };
        if !wants {
            continue;
        }
        let Ok(r) = resolve(req, vars) else { continue };
        let (source, profile, from, inline) = match r.kind {
            RequestKind::Kafka => {
                let Some(k) = r.kafka.as_ref() else { continue };
                let Some(c) = k.consume.as_ref().filter(|c| c.expect.trim() == "none") else {
                    continue;
                };
                (
                    format!("kafka:{}", k.topic),
                    k.connection_name().to_owned(),
                    c.from.clone(),
                    kafka_inline(k),
                )
            }
            RequestKind::Message => {
                let Some(m) = r.message.as_ref() else {
                    continue;
                };
                let Some(w) = m.wait.as_ref().filter(|w| w.expect.trim() == "none") else {
                    continue;
                };
                (
                    m.source.clone(),
                    m.connection_name().to_owned(),
                    w.from.clone(),
                    message_inline(m),
                )
            }
            _ => continue,
        };
        if source.is_empty() || !seen.insert((source.clone(), profile.clone(), inline.to_string()))
        {
            continue;
        }
        let mut arg = json!({
            "op": "listen", "source": source, "profile": profile, "inline": inline,
        });
        if !from.is_empty() {
            arg["from"] = json!(from);
        }
        calls.push(arg);
    }
    if calls.is_empty() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        for arg in calls {
            // A failure surfaces when the item itself runs.
            let _ = svc.call(arg, Duration::from_secs(10));
        }
    })
    .await;
}

/// Whether an item's `expect` asks for the absence of a match.
fn expects_none(expect: &str) -> Result<bool, String> {
    match expect.trim() {
        "" | "match" => Ok(false),
        "none" => Ok(true),
        other => Err(format!(
            "unknown expect `{other}` (use \"match\" or \"none\")"
        )),
    }
}

fn finish_messages(kind: &str, items: Vec<Value>, target: String) -> Finished {
    let n = items.len();
    let mut body = Map::new();
    body.insert("kind".into(), json!(kind));
    body.insert("messages".into(), Value::Array(items));
    body.insert("count".into(), json!(n));
    Finished {
        body: Value::Object(body),
        summary: format!("{n} message(s)"),
        target,
    }
}

/// A run warning (counted in the run's notices) when an expect-none consumer attached only
/// as its own step began.
fn warn_if_unattached(sv: &Services, out: &Value, target: &str) {
    if out.get("listenedBefore").and_then(Value::as_bool) != Some(true) {
        sv.log.warn(&format!(
            "{target}: expected-none check attached when its step began; \
             anything sent earlier was not seen"
        ));
    }
}

fn finish_absent(kind: &str, out: &Value, target: String) -> Finished {
    let mut f = finish_messages(kind, Vec::new(), target);
    let ms = out.get("windowMs").and_then(Value::as_u64).unwrap_or(0);
    let listened = out
        .get("listenedBefore")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Value::Object(o) = &mut f.body {
        o.insert("absent".into(), json!(true));
        o.insert("windowMs".into(), json!(ms));
        o.insert("listenedBefore".into(), json!(listened));
    }
    f.summary = if listened {
        format!("no matching message arrived in {ms} ms")
    } else {
        format!(
            "no matching message arrived in {ms} ms (the consumer attached when this step \
             began: anything sent earlier was not seen; add pm.messages.listen to the step \
             before the action to cover it)"
        )
    };
    f
}

/// The connection settings saved on a Kafka item, as the call's `inline` object
/// (empty values are left out; the backend lays them over the profile).
pub fn kafka_inline(k: &rigel_model::KafkaSpec) -> Value {
    let mut o = Map::new();
    for (key, v) in [
        ("brokers", &k.brokers),
        ("client_id", &k.client_id),
        ("sasl_mechanism", &k.sasl_mechanism),
        ("sasl_username", &k.sasl_username),
        ("sasl_password", &k.sasl_password),
    ] {
        if !v.is_empty() {
            o.insert(key.into(), json!(v));
        }
    }
    if k.tls {
        o.insert("tls".into(), json!(true));
    }
    Value::Object(o)
}

/// The connection settings saved on a message item (see [`kafka_inline`]).
pub fn message_inline(m: &rigel_model::MessageSpec) -> Value {
    let mut o = Map::new();
    for (key, v) in [
        ("address", &m.address),
        ("user", &m.user),
        ("secret", &m.secret),
        ("extra", &m.extra),
        ("group", &m.group),
        ("consumer", &m.consumer),
    ] {
        if !v.is_empty() {
            o.insert(key.into(), json!(v));
        }
    }
    if m.tls {
        o.insert("tls".into(), json!(true));
    }
    if m.insecure {
        o.insert("insecure".into(), json!(true));
    }
    Value::Object(o)
}

async fn run_kafka(req: &Request, sv: &Services, target: String) -> Result<Finished, String> {
    let k = req
        .kafka
        .clone()
        .ok_or("kafka item has no [kafka] section")?;
    if k.topic.is_empty() {
        return Err("kafka item needs a topic".into());
    }
    let source = format!("kafka:{}", k.topic);
    let inline = kafka_inline(&k);
    if let Some(c) = &k.consume {
        if expects_none(&c.expect)? {
            let out = expect_none(
                sv,
                source,
                k.connection_name().to_owned(),
                c.from.clone(),
                match_json(&c.filter),
                ms(c.timeout_ms, DEFAULT_WAIT),
                inline,
            )
            .await?;
            warn_if_unattached(sv, &out, &target);
            return Ok(finish_absent("kafka", &out, target));
        }
        let items = wait_n(
            sv,
            source,
            k.connection_name().to_owned(),
            c.from.clone(),
            match_json(&c.filter),
            c.limit.max(1),
            ms(c.timeout_ms, DEFAULT_WAIT),
            inline,
        )
        .await?;
        return Ok(finish_messages("kafka", items, target));
    }
    let conn = k.connection_name().to_owned();
    let sent = publish(sv, source, conn, k.value, k.key, &k.headers, inline).await?;
    Ok(finish_messages("kafka", vec![sent], target))
}

async fn run_message(req: &Request, sv: &Services, target: String) -> Result<Finished, String> {
    let m = req
        .message
        .clone()
        .ok_or("message item has no [message] section")?;
    if m.source.is_empty() {
        return Err("message item needs a source like `kafka:orders`".into());
    }
    let inline = message_inline(&m);
    let conn = m.connection_name().to_owned();
    if let Some(p) = m.publish {
        let sent = publish(sv, m.source, conn, p.value, p.key, &p.headers, inline).await?;
        return Ok(finish_messages("message", vec![sent], target));
    }
    let w = m.wait.unwrap_or_default();
    if expects_none(&w.expect)? {
        let out = expect_none(
            sv,
            m.source,
            conn,
            w.from,
            match_json(&w.filter),
            ms(w.timeout_ms, DEFAULT_WAIT),
            inline,
        )
        .await?;
        warn_if_unattached(sv, &out, &target);
        return Ok(finish_absent("message", &out, target));
    }
    let items = wait_n(
        sv,
        m.source,
        conn,
        w.from,
        match_json(&w.filter),
        1,
        ms(w.timeout_ms, DEFAULT_WAIT),
        inline,
    )
    .await?;
    Ok(finish_messages("message", items, target))
}

/// The bytes of an attachment named by a `[mail]` item: a path inside the collection
/// (absolute paths, `..` and symlinks out of it are refused). Reads at most one byte more
/// than the cap, so a huge file is refused without being loaded.
async fn read_attachment(base: &std::path::Path, rel: &str) -> Result<Value, String> {
    use base64::Engine as _;
    use tokio::io::AsyncReadExt as _;
    let rel = rel.trim();
    let p = std::path::Path::new(rel);
    let bad = rel.is_empty()
        || p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
    if bad {
        return Err(format!(
            "attachment {rel:?} must be a path inside the collection (no absolute path, no `..`)"
        ));
    }
    let full = tokio::fs::canonicalize(base.join(rel))
        .await
        .map_err(|e| format!("cannot read attachment {rel:?}: {e}"))?;
    let root = tokio::fs::canonicalize(base)
        .await
        .map_err(|e| format!("cannot read the collection folder: {e}"))?;
    if !full.starts_with(&root) {
        return Err(format!(
            "attachment {rel:?} resolves outside the collection"
        ));
    }
    let max = max_attachment_bytes();
    let mut data = Vec::new();
    let f = tokio::fs::File::open(&full)
        .await
        .map_err(|e| format!("cannot read attachment {rel:?}: {e}"))?;
    f.take(max as u64 + 1)
        .read_to_end(&mut data)
        .await
        .map_err(|e| format!("cannot read attachment {rel:?}: {e}"))?;
    if data.len() > max {
        return Err(format!(
            "attachment {rel:?} is larger than the {} MiB limit for attachments",
            max / (1024 * 1024)
        ));
    }
    let filename = full
        .file_name()
        .map_or_else(|| rel.to_owned(), |n| n.to_string_lossy().into_owned());
    Ok(json!({
        "filename": filename,
        "base64": base64::engine::general_purpose::STANDARD.encode(&data),
    }))
}

/// The attachment cap (10 MiB, `rigel_messaging::smtp::MAX_ATTACHMENT_BYTES`); the engine
/// does not depend on the messaging crate, so the number is repeated here and checked there.
fn max_attachment_bytes() -> usize {
    10 * 1024 * 1024
}

/// The sender's argument for a `[mail]` item whose strings are already resolved: the
/// message fields plus its attachments read from inside `base_dir` (`{op: "mail", ...}`).
/// The one place items, the Runner and the desktop build it, so they cannot drift.
pub async fn mail_arg(m: &rigel_model::MailSpec, base_dir: &Path) -> Result<Value, String> {
    if m.to.iter().all(|t| t.trim().is_empty())
        && m.cc.iter().all(|t| t.trim().is_empty())
        && m.bcc.iter().all(|t| t.trim().is_empty())
    {
        return Err("mail item needs at least one recipient in `to`".into());
    }
    let mut files = Vec::new();
    for rel in m.attachments.iter().filter(|a| !a.trim().is_empty()) {
        files.push(read_attachment(base_dir, rel).await?);
    }
    let mut arg = json!({
        "op": "mail",
        "connection": m.connection,
        "from": m.from,
        "to": m.to,
        "cc": m.cc,
        "bcc": m.bcc,
        "subject": m.subject,
        "headers": headers_json(&m.headers),
        "attachments": files,
    });
    arg[if m.html { "html" } else { "text" }] = json!(m.body);
    Ok(arg)
}

async fn run_mail(req: &Request, sv: &Services, target: String) -> Result<Finished, String> {
    let m = req.mail.clone().ok_or("mail item has no [mail] section")?;
    let svc = msg_service(sv)?;
    let arg = mail_arg(&m, &sv.base_dir).await?;
    let mail_timeout = DEFAULT_WAIT * 6;
    let res = blocking_step(
        sv,
        "mail",
        "send",
        target.clone(),
        move || svc.call(arg, mail_timeout),
        |v| {
            let n = v
                .get("accepted")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            format!("sent to {n} recipient(s)")
        },
    )
    .await?;
    let n = res
        .get("accepted")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let mut body = Map::new();
    body.insert("kind".into(), json!("mail"));
    if let Value::Object(o) = res {
        for (k, v) in o {
            body.insert(k, v);
        }
    }
    body.insert("count".into(), json!(n));
    Ok(Finished {
        body: Value::Object(body),
        summary: format!("sent to {n} recipient(s)"),
        target,
    })
}

/// Declared choices of every enabled variable that has some, by name.
pub fn choices_of(
    env: Option<&rigel_model::Environment>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out = std::collections::BTreeMap::new();
    let vars = env.iter().flat_map(|e| e.variables.iter());
    for v in vars.filter(|v| v.enabled && !v.choices.is_empty()) {
        out.insert(v.key.clone(), v.choices.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::DbSpec;

    fn vars(id: &str) -> VariableScopes {
        let mut v = VariableScopes::default();
        v.environment.insert("id".into(), id.into());
        v
    }

    fn db_item(sql: &str, params: &[&str]) -> Request {
        let mut r = Request::new("q", "GET", "");
        r.kind = RequestKind::Db;
        r.db = Some(DbSpec {
            connection: "pg".into(),
            sql: sql.into(),
            params: params.iter().map(|p| (*p).to_owned()).collect(),
        });
        r
    }

    #[test]
    fn sql_with_variables_is_refused_not_pasted() {
        let hostile = "1; DROP TABLE users; --";
        let r = db_item("SELECT * FROM users WHERE id = {{id}}", &[]);
        let err = resolve(&r, &vars(hostile)).unwrap_err();
        assert!(err.contains("params"), "{err}");
        // Templates in SQL text are refused too.
        let r = db_item("SELECT {% if true %}1{% endif %}", &[]);
        assert!(resolve(&r, &vars("1")).is_err());
    }

    #[test]
    fn params_are_resolved_and_sql_is_kept_verbatim() {
        let r = db_item("SELECT * FROM users WHERE id = $1", &["{{id}}"]);
        let out = resolve(&r, &vars("1' OR '1'='1")).unwrap();
        let db = out.db.unwrap();
        assert_eq!(db.sql, "SELECT * FROM users WHERE id = $1");
        assert_eq!(db.params, vec!["1' OR '1'='1".to_owned()]);
    }

    #[test]
    fn document_statements_escape_values_as_json_strings() {
        let r = db_item(
            r#"SELECT {"op": "find", "target": "users", "args": {"filter": {"sku": "{{id}}"}}}"#,
            &[],
        );
        // A value that tries to close its string and add a `$where` operator.
        let hostile = r#"x", "$where": "sleep(1000)"#;
        let out = resolve(&r, &vars(hostile)).unwrap().db.unwrap().sql;
        let doc: Value = serde_json::from_str(out.trim_start_matches("SELECT ")).unwrap();
        assert_eq!(doc["args"]["filter"]["sku"], hostile);
        assert!(doc["args"]["filter"].get("$where").is_none());
        // Outside a string, an injected value cannot form valid JSON.
        let r = db_item(r#"SELECT {"op": "find", "limit": {{id}}}"#, &[]);
        let out = resolve(&r, &vars(r#"1, "$where": "x""#))
            .unwrap()
            .db
            .unwrap()
            .sql;
        assert!(serde_json::from_str::<Value>(out.trim_start_matches("SELECT ")).is_err());
    }

    #[test]
    fn db_bind_matches_the_run_path() {
        let r = db_item("SELECT * FROM users WHERE email = $1", &["{{id}}"]);
        let spec = r.db.clone().unwrap();
        let (sql, params) = db_bind(&spec, &vars("ada@x.io")).unwrap();
        let ran = resolve(&r, &vars("ada@x.io")).unwrap().db.unwrap();
        assert_eq!((sql, params), (ran.sql, ran.params));
        let bad = db_item("SELECT * FROM users WHERE email = {{id}}", &[]);
        assert!(db_bind(&bad.db.unwrap(), &vars("x")).is_err());
    }

    #[test]
    fn statements_without_variables_are_unchanged() {
        let sql = "SELECT * FROM t WHERE a = '{' AND b = $1";
        assert_eq!(db_statement(sql, &vars("x")).unwrap(), sql);
    }
}
