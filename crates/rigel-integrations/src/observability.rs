//! Logs and traces for `pm.logs` and `pm.traces`.
//!
//! Logs: Loki (LogQL over `/loki/api/v1/query_range`) and Elasticsearch/OpenSearch (`_search`
//! with a simple query string or a query-DSL object). Traces: Jaeger (`/api/traces`) and Tempo
//! (`/api/search` + `/api/traces/<id>`, OTLP JSON). Results are normalised so scripts do not care
//! which backend answered.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::config::{Context, ObsConfig};

/// Words that mark an error-level log line.
const ERROR_RX: &str =
    "(?i)(\\\\berror\\\\b|\\\\bfatal\\\\b|\\\\bpanic\\\\b|\\\\bexception\\\\b|\\\\bcritical\\\\b)";

/// A resolved log or trace backend.
#[derive(Debug, Clone)]
pub struct Obs {
    cfg: ObsConfig,
    base: String,
    http: reqwest::Client,
    headers: Vec<(String, String)>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Parse a time bound: a duration string (`90s`, `15m`, `2h`, `1d`) means "that long ago"; a
/// number below 1e11 is milliseconds ago, a larger one an epoch in milliseconds.
pub fn parse_time(v: Option<&Value>, default_ago_ms: u64, now: u64) -> Result<u64, String> {
    match v {
        None | Some(Value::Null) => Ok(now.saturating_sub(default_ago_ms)),
        Some(Value::Number(n)) => {
            let n = n.as_f64().unwrap_or(0.0) as u64;
            Ok(if n >= 100_000_000_000 {
                n
            } else {
                now.saturating_sub(n)
            })
        }
        Some(Value::String(s)) => {
            let s = s.trim();
            let (num, unit) = s.split_at(
                s.find(|c: char| !c.is_ascii_digit() && c != '.')
                    .unwrap_or(s.len()),
            );
            let n: f64 = num
                .parse()
                .map_err(|_| format!("invalid time `{s}` (use e.g. 90s, 15m, 2h, 1d)"))?;
            let mult = match unit.trim() {
                "ms" => 1.0,
                "s" | "" => 1_000.0,
                "m" => 60_000.0,
                "h" => 3_600_000.0,
                "d" => 86_400_000.0,
                _ => return Err(format!("invalid time `{s}` (use e.g. 90s, 15m, 2h, 1d)")),
            };
            Ok(now.saturating_sub((n * mult) as u64))
        }
        Some(_) => Err("time must be a duration string or a number".into()),
    }
}

impl Obs {
    /// Resolve `{{vars}}` and secrets of `cfg` into a client.
    pub fn new(cfg: &ObsConfig, ctx: &Context) -> Result<Self, String> {
        let kind = cfg.kind.to_ascii_lowercase();
        if !["loki", "elasticsearch", "opensearch", "jaeger", "tempo"].contains(&kind.as_str()) {
            return Err(format!(
                "unknown observability kind `{}` (loki, elasticsearch, opensearch, jaeger, tempo)",
                cfg.kind
            ));
        }
        let mut headers: Vec<(String, String)> = cfg
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), ctx.interp(v)))
            .collect();
        if let Some(t) = &cfg.token_var {
            headers.push((
                "Authorization".into(),
                format!("Bearer {}", ctx.require_secret(t)?),
            ));
        } else if let Some(u) = &cfg.user {
            use base64::Engine as _;
            let pw = match &cfg.password_var {
                Some(v) => ctx.require_secret(v)?,
                None => String::new(),
            };
            let tok =
                base64::engine::general_purpose::STANDARD.encode(format!("{}:{pw}", ctx.interp(u)));
            headers.push(("Authorization".into(), format!("Basic {tok}")));
        }
        if let Some(o) = &cfg.org_id {
            headers.push(("X-Scope-OrgID".into(), ctx.interp(o)));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base: ctx.interp(&cfg.url).trim_end_matches('/').to_owned(),
            cfg: ObsConfig {
                kind,
                ..cfg.clone()
            },
            http,
            headers,
        })
    }

    fn kind(&self) -> &str {
        &self.cfg.kind
    }

    async fn call(
        &self,
        ctx: &Context,
        method: &str,
        url: String,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        ctx.check(method, &url)?;
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut rb = self.http.request(m, &url).timeout(timeout);
        for (k, v) in &self.headers {
            rb = rb.header(k, v);
        }
        if let Some(b) = body {
            rb = rb
                .header("Content-Type", "application/json")
                .body(b.to_string());
        }
        let res = rb
            .send()
            .await
            .map_err(|e| format!("request to {} failed: {e}", self.cfg.kind))?;
        let status = res.status();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let snippet: String = text.chars().take(300).collect();
            return Err(format!(
                "{} answered {}: {snippet}",
                self.cfg.kind,
                status.as_u16()
            ));
        }
        serde_json::from_str(&text).map_err(|e| format!("{} sent invalid JSON: {e}", self.cfg.kind))
    }

    /// `pm.logs.query` (`op = query`) and the error scan (`op = errors`).
    pub async fn logs(
        &self,
        ctx: &Context,
        arg: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let spec = arg.get("spec").cloned().unwrap_or(Value::Null);
        let op = arg.get("op").and_then(Value::as_str).unwrap_or("query");
        let now = now_ms();
        let from = parse_time(spec.get("since"), 15 * 60_000, now)?;
        let to = match spec.get("until") {
            None | Some(Value::Null) => now + 1_000,
            v => parse_time(v, 0, now)?,
        };
        let limit = spec
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .clamp(1, 5000);
        let query = spec.get("query").cloned().unwrap_or(Value::Null);
        let errors = op == "errors";
        let rx = match spec.get("matches").and_then(Value::as_str) {
            Some(p) => Some(
                regex::Regex::new(p)
                    .map_err(|e| format!("pm.logs: invalid `matches` pattern: {e}"))?,
            ),
            None => None,
        };
        let lines = self
            .log_lines(ctx, &spec, from, to, limit, &query, errors, timeout)
            .await?;
        Ok(Value::Array(match rx {
            Some(rx) => lines
                .into_iter()
                .filter(|l| {
                    l.get("line")
                        .and_then(Value::as_str)
                        .is_some_and(|t| rx.is_match(t))
                })
                .collect(),
            None => lines,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn log_lines(
        &self,
        ctx: &Context,
        _spec: &Value,
        from: u64,
        to: u64,
        limit: u64,
        query: &Value,
        errors: bool,
        timeout: Duration,
    ) -> Result<Vec<Value>, String> {
        match self.kind() {
            "loki" => {
                let mut q = query.as_str().unwrap_or("").trim().to_owned();
                if q.is_empty() {
                    return Err(
                        "pm.logs: a LogQL `query` is required for Loki (e.g. `{app=\"api\"}`)"
                            .into(),
                    );
                }
                if errors {
                    q = format!("{q} |~ \"{ERROR_RX}\"");
                }
                let url = format!(
                    "{}/loki/api/v1/query_range?query={}&start={}&end={}&limit={limit}&direction=backward",
                    self.base,
                    urlenc(&q),
                    from * 1_000_000,
                    to * 1_000_000
                );
                let v = self.call(ctx, "GET", url, None, timeout).await?;
                Ok(parse_loki(&v))
            }
            "elasticsearch" | "opensearch" => {
                let index = self.cfg.index.clone().unwrap_or_else(|| "*".into());
                let tf = self
                    .cfg
                    .time_field
                    .clone()
                    .unwrap_or_else(|| "@timestamp".into());
                let mut must: Vec<Value> = Vec::new();
                match &query {
                    Value::String(s) if !s.trim().is_empty() => {
                        must.push(
                            json!({"simple_query_string": {"query": s, "default_operator": "and"}}),
                        );
                    }
                    Value::Object(_) => must.push(query.clone()),
                    _ => {}
                }
                if errors {
                    must.push(json!({"query_string": {"query":
                        "level:(error OR ERROR OR fatal OR FATAL OR critical OR CRITICAL) OR log.level:(error OR ERROR OR fatal OR FATAL) OR severity:(ERROR OR FATAL OR CRITICAL)"}}));
                }
                let body = json!({
                    "size": limit,
                    "sort": [{ tf.clone(): "desc" }],
                    "query": {"bool": {
                        "must": must,
                        "filter": [{"range": {tf.clone(): {"gte": from, "lte": to, "format": "epoch_millis"}}}],
                    }},
                });
                let url = format!("{}/{}/_search", self.base, urlenc_path(&index));
                let v = self.call(ctx, "POST", url, Some(body), timeout).await?;
                Ok(parse_es(&v, &tf, self.cfg.message_field.as_deref()))
            }
            other => Err(format!(
                "pm.logs needs a loki, elasticsearch or opensearch connection (this is `{other}`)"
            )),
        }
    }

    /// `pm.traces.find`.
    pub async fn traces(
        &self,
        ctx: &Context,
        arg: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let spec = arg.get("spec").cloned().unwrap_or(Value::Null);
        let now = now_ms();
        let from = parse_time(spec.get("since"), 15 * 60_000, now)?;
        let limit = spec
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 200);
        let text = |k: &str| {
            spec.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let tags = spec
            .get("tags")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let trace_id = text("trace_id");
        match self.kind() {
            "jaeger" => {
                if let Some(id) = trace_id {
                    let v = self
                        .call(
                            ctx,
                            "GET",
                            format!("{}/api/traces/{}", self.base, urlenc(id)),
                            None,
                            timeout,
                        )
                        .await;
                    return match v {
                        Ok(v) => Ok(Value::Array(parse_jaeger(&v))),
                        Err(e) if e.contains("answered 404") => Ok(json!([])),
                        Err(e) => Err(e),
                    };
                }
                let service = text("service")
                    .ok_or("pm.traces.find: Jaeger needs a `service` (or a `traceId`)")?;
                let mut url = format!(
                    "{}/api/traces?service={}&start={}&end={}&limit={limit}",
                    self.base,
                    urlenc(service),
                    from * 1000,
                    (now + 1000) * 1000
                );
                if let Some(op) = text("operation") {
                    url.push_str(&format!("&operation={}", urlenc(op)));
                }
                if !tags.is_empty() {
                    let m: Map<String, Value> = tags
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                json!(v.as_str().map_or_else(|| v.to_string(), str::to_owned)),
                            )
                        })
                        .collect();
                    url.push_str(&format!("&tags={}", urlenc(&Value::Object(m).to_string())));
                }
                if let Some(d) = spec.get("min_duration_ms").and_then(Value::as_u64) {
                    url.push_str(&format!("&minDuration={d}ms"));
                }
                let v = self.call(ctx, "GET", url, None, timeout).await?;
                Ok(Value::Array(parse_jaeger(&v)))
            }
            "tempo" => {
                let mut ids: Vec<String> = Vec::new();
                if let Some(id) = trace_id {
                    ids.push(id.to_owned());
                } else {
                    let mut kv: Vec<String> = Vec::new();
                    if let Some(s) = text("service") {
                        kv.push(format!("service.name={}", logfmt(s)));
                    }
                    if let Some(o) = text("operation") {
                        kv.push(format!("name={}", logfmt(o)));
                    }
                    for (k, v) in &tags {
                        kv.push(format!(
                            "{k}={}",
                            logfmt(&v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                        ));
                    }
                    if kv.is_empty() {
                        return Err("pm.traces.find: Tempo needs a `service`, `operation`, `tags` or a `traceId`".into());
                    }
                    let url = format!(
                        "{}/api/search?tags={}&limit={limit}&start={}&end={}",
                        self.base,
                        urlenc(&kv.join(" ")),
                        from / 1000,
                        now / 1000 + 1
                    );
                    let v = self.call(ctx, "GET", url, None, timeout).await?;
                    for t in v
                        .get("traces")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .take(10)
                    {
                        if let Some(id) = t.get("traceID").and_then(Value::as_str) {
                            ids.push(id.to_owned());
                        }
                    }
                }
                let mut out = Vec::new();
                for id in ids {
                    match self
                        .call(
                            ctx,
                            "GET",
                            format!("{}/api/traces/{}", self.base, urlenc(&id)),
                            None,
                            timeout,
                        )
                        .await
                    {
                        Ok(v) => out.extend(parse_otlp(&id, &v)),
                        Err(e) if e.contains("answered 404") => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(Value::Array(out))
            }
            other => Err(format!(
                "pm.traces needs a jaeger or tempo connection (this is `{other}`)"
            )),
        }
    }
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Encode an index pattern for the URL path (commas and `*` stay).
fn urlenc_path(s: &str) -> String {
    s.split(',')
        .map(|p| urlenc(p).replace("%2A", "*"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A Tempo tag value: quoted when it has spaces.
fn logfmt(v: &str) -> String {
    if v.contains(' ') || v.contains('"') {
        format!("\"{}\"", v.replace('"', "\\\""))
    } else {
        v.to_owned()
    }
}

fn line_fields(line: &str, base: Map<String, Value>) -> Map<String, Value> {
    let mut f = base;
    if line.trim_start().starts_with('{')
        && let Ok(Value::Object(o)) = serde_json::from_str::<Value>(line)
    {
        for (k, v) in o {
            f.entry(k).or_insert(v);
        }
    }
    f
}

/// Loki `query_range` reply to `[{ts, line, fields}]` (newest first).
pub fn parse_loki(v: &Value) -> Vec<Value> {
    let mut out: Vec<(u128, Value)> = Vec::new();
    for s in v
        .pointer("/data/result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let labels = s
            .get("stream")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for e in s
            .get("values")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let ts = e
                .get(0)
                .and_then(Value::as_str)
                .and_then(|t| t.parse::<u128>().ok())
                .unwrap_or(0);
            let line = e.get(1).and_then(Value::as_str).unwrap_or("").to_owned();
            let fields = line_fields(&line, labels.clone());
            out.push((ts, json!({"ts": (ts / 1_000_000) as u64, "line": line, "fields": fields, "labels": labels})));
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.0));
    out.into_iter().map(|(_, v)| v).collect()
}

/// Elasticsearch `_search` reply to `[{ts, line, fields}]`.
pub fn parse_es(v: &Value, time_field: &str, message_field: Option<&str>) -> Vec<Value> {
    let mut out = Vec::new();
    for h in v
        .pointer("/hits/hits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let src = h.get("_source").cloned().unwrap_or(Value::Null);
        let line = message_field
            .into_iter()
            .chain(["message", "log", "msg", "event"])
            .find_map(|f| src.get(f).and_then(Value::as_str))
            .map_or_else(|| src.to_string(), str::to_owned);
        out.push(json!({
            "ts": src.get(time_field).cloned().unwrap_or(Value::Null),
            "line": line,
            "fields": src,
        }));
    }
    out
}

fn tag_text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// Jaeger `/api/traces` reply to `[{traceId, spans}]`.
pub fn parse_jaeger(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for t in v
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let procs = t.get("processes").cloned().unwrap_or(Value::Null);
        let mut spans = Vec::new();
        for s in t
            .get("spans")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let pid = s.get("processID").and_then(Value::as_str).unwrap_or("");
            let service = procs
                .pointer(&format!("/{pid}/serviceName"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut tags = Map::new();
            for tg in s
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let (Some(k), Some(val)) =
                    (tg.get("key").and_then(Value::as_str), tg.get("value"))
                {
                    tags.insert(k.to_owned(), json!(tag_text(val)));
                }
            }
            let error = tags.get("error").is_some_and(|e| e == "true")
                || tags.get("otel.status_code").is_some_and(|e| e == "ERROR");
            let parent = s
                .get("references")
                .and_then(Value::as_array)
                .and_then(|r| {
                    r.iter()
                        .find(|x| x.get("refType").and_then(Value::as_str) == Some("CHILD_OF"))
                })
                .and_then(|r| r.get("spanID").cloned())
                .unwrap_or(Value::Null);
            spans.push(json!({
                "spanId": s.get("spanID").cloned().unwrap_or(Value::Null),
                "parentId": parent,
                "service": service,
                "operation": s.get("operationName").cloned().unwrap_or(Value::Null),
                "durationMs": s.get("duration").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0,
                "tags": tags,
                "error": error,
            }));
        }
        out.push(
            json!({"traceId": t.get("traceID").cloned().unwrap_or(Value::Null), "spans": spans}),
        );
    }
    out
}

fn otlp_attrs(list: Option<&Value>) -> Map<String, Value> {
    let mut m = Map::new();
    for a in list.and_then(Value::as_array).into_iter().flatten() {
        if let (Some(k), Some(v)) = (a.get("key").and_then(Value::as_str), a.get("value")) {
            let s = ["stringValue", "intValue", "boolValue", "doubleValue"]
                .iter()
                .find_map(|f| v.get(f))
                .map_or_else(|| v.to_string(), tag_text);
            m.insert(k.to_owned(), json!(s));
        }
    }
    m
}

/// A Tempo `/api/traces/<id>` reply (OTLP JSON) to `[{traceId, spans}]` (empty when no spans).
pub fn parse_otlp(trace_id: &str, v: &Value) -> Vec<Value> {
    let root = v.get("trace").unwrap_or(v);
    let batches = root
        .get("batches")
        .or_else(|| root.get("resourceSpans"))
        .and_then(Value::as_array);
    let mut spans = Vec::new();
    for b in batches.into_iter().flatten() {
        let res = otlp_attrs(b.pointer("/resource/attributes"));
        let service = res
            .get("service.name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let scopes = b
            .get("scopeSpans")
            .or_else(|| b.get("instrumentationLibrarySpans"))
            .and_then(Value::as_array);
        for sc in scopes.into_iter().flatten() {
            for s in sc
                .get("spans")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let ns = |k: &str| {
                    s.get(k)
                        .and_then(|x| {
                            x.as_str()
                                .map(str::to_owned)
                                .or_else(|| x.as_u64().map(|n| n.to_string()))
                        })
                        .and_then(|x| x.parse::<f64>().ok())
                        .unwrap_or(0.0)
                };
                let tags = otlp_attrs(s.get("attributes"));
                let code = s.pointer("/status/code");
                let error = code.is_some_and(|c| c == 2 || c == "STATUS_CODE_ERROR");
                spans.push(json!({
                    "spanId": s.get("spanId").cloned().unwrap_or(Value::Null),
                    "parentId": s.get("parentSpanId").cloned().unwrap_or(Value::Null),
                    "service": service,
                    "operation": s.get("name").cloned().unwrap_or(Value::Null),
                    "durationMs": (ns("endTimeUnixNano") - ns("startTimeUnixNano")) / 1_000_000.0,
                    "tags": tags,
                    "error": error,
                }));
            }
        }
    }
    if spans.is_empty() {
        vec![]
    } else {
        vec![json!({"traceId": trace_id, "spans": spans})]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_time_bounds() {
        let now = 1_700_000_000_000;
        assert_eq!(
            parse_time(Some(&json!("5m")), 0, now).unwrap(),
            now - 300_000
        );
        assert_eq!(parse_time(Some(&json!(2000)), 0, now).unwrap(), now - 2000);
        assert_eq!(
            parse_time(Some(&json!(1_699_999_999_000u64)), 0, now).unwrap(),
            1_699_999_999_000
        );
        assert_eq!(parse_time(None, 1000, now).unwrap(), now - 1000);
        assert!(parse_time(Some(&json!("soon")), 0, now).is_err());
    }

    #[test]
    fn loki_lines_are_newest_first_with_json_fields() {
        let v = json!({"data": {"result": [{"stream": {"app": "api"}, "values": [
            ["1700000000000000000", "{\"level\":\"error\",\"msg\":\"boom\"}"],
            ["1700000001000000000", "plain line"]]}]}});
        let l = parse_loki(&v);
        assert_eq!(l[0]["line"], "plain line");
        assert_eq!(l[1]["fields"]["level"], "error");
        assert_eq!(l[1]["fields"]["app"], "api");
        assert_eq!(l[1]["ts"], 1_700_000_000_000u64);
    }

    #[test]
    fn jaeger_and_otlp_normalise_alike() {
        let j = json!({"data": [{"traceID": "abc", "processes": {"p1": {"serviceName": "api"}}, "spans": [
            {"spanID": "s1", "operationName": "GET /x", "processID": "p1", "duration": 5000,
             "tags": [{"key": "http.status_code", "type": "int64", "value": 500}, {"key": "error", "value": true}]}]}]});
        let t = parse_jaeger(&j);
        assert_eq!(t[0]["spans"][0]["service"], "api");
        assert_eq!(t[0]["spans"][0]["durationMs"], 5.0);
        assert_eq!(t[0]["spans"][0]["tags"]["http.status_code"], "500");
        assert_eq!(t[0]["spans"][0]["error"], true);
        let o = json!({"batches": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "api"}}]},
            "scopeSpans": [{"spans": [{"spanId": "s1", "name": "GET /x", "startTimeUnixNano": "1000000", "endTimeUnixNano": "6000000",
            "attributes": [{"key": "http.status_code", "value": {"intValue": "500"}}], "status": {"code": 2}}]}]}]});
        let t = parse_otlp("abc", &o);
        assert_eq!(t[0]["spans"][0]["service"], "api");
        assert_eq!(t[0]["spans"][0]["durationMs"], 5.0);
        assert_eq!(t[0]["spans"][0]["tags"]["http.status_code"], "500");
        assert_eq!(t[0]["spans"][0]["error"], true);
    }

    #[test]
    fn elasticsearch_hits_use_the_message_field() {
        let v = json!({"hits": {"hits": [{"_source": {"@timestamp": "2020", "message": "hello", "level": "info"}}]}});
        let l = parse_es(&v, "@timestamp", None);
        assert_eq!(l[0]["line"], "hello");
        assert_eq!(l[0]["fields"]["level"], "info");
    }
}
