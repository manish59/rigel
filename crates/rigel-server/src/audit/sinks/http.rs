//! HTTP sinks: HMAC webhook, Splunk HEC, OTLP/HTTP logs (JSON) and S3 (SigV4).

use std::time::Duration;

use serde_json::{Value, json};

use super::SinkSpec;
use super::mac::{self, AwsCreds, SignInput};

type Client = openidconnect::reqwest::Client;

fn cfg_str<'a>(c: &'a Value, k: &str) -> &'a str {
    c.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Send one request. `Err((retryable, message))`; the message never includes the URL query,
/// headers or body.
async fn send(req: openidconnect::reqwest::RequestBuilder) -> Result<(), (bool, String)> {
    let resp = req
        .send()
        .await
        .map_err(|e| (true, format!("request failed: {}", short_err(&e))))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let retry = status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 408;
    Err((retry, format!("sink answered HTTP {}", status.as_u16())))
}

fn short_err(e: &openidconnect::reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connection failed"
    } else {
        "transport error"
    }
}

/// POST `{"events":[...]}` signed with `X-Rigel-Signature: sha256=HMAC(secret, "<ts>.<body>")`.
/// Retries transient failures with exponential backoff (default 3 retries from 250 ms).
pub async fn webhook(client: &Client, spec: &SinkSpec, events: &[Value]) -> Result<(), String> {
    let url = cfg_str(&spec.config, "url").to_string();
    let key = spec.secret.clone().unwrap_or_default();
    let retries = spec.config["retries"].as_u64().unwrap_or(3).min(5);
    let base = spec.config["retry_base_ms"]
        .as_u64()
        .unwrap_or(250)
        .min(5000);
    let body = json!({ "events": events }).to_string();
    let batch_id = events
        .first()
        .and_then(|e| e["event_id"].as_str())
        .unwrap_or("")
        .to_string();
    let mut last = String::new();
    for attempt in 0..=retries {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(base << (attempt - 1))).await;
        }
        let ts = chrono::Utc::now().timestamp().to_string();
        let sig = hex::encode(mac::hmac_sha256(
            key.as_bytes(),
            format!("{ts}.{body}").as_bytes(),
        ));
        let req = client
            .post(&url)
            .header("content-type", "application/json")
            .header("user-agent", "rigel-server")
            .header("x-rigel-timestamp", &ts)
            .header("x-rigel-signature", format!("sha256={sig}"))
            .header("x-rigel-delivery", &batch_id)
            .body(body.clone());
        match send(req).await {
            Ok(()) => return Ok(()),
            Err((retry, msg)) => {
                last = msg;
                if !retry {
                    break;
                }
            }
        }
    }
    Err(last)
}

/// Splunk HEC: concatenated event envelopes to `/services/collector/event`.
pub async fn splunk(client: &Client, spec: &SinkSpec, events: &[Value]) -> Result<(), String> {
    let c = &spec.config;
    let mut body = String::new();
    for e in events {
        let mut env = json!({
            "time": e["ts_micros"].as_i64().unwrap_or(0) as f64 / 1e6,
            "host": c["host"].as_str().unwrap_or("rigel-server"),
            "source": c["source"].as_str().unwrap_or("rigel-server"),
            "sourcetype": c["sourcetype"].as_str().unwrap_or("rigel:audit"),
            "event": e,
        });
        if let Some(i) = c["index"].as_str() {
            env["index"] = json!(i);
        }
        body.push_str(&env.to_string());
    }
    let req = client
        .post(format!("{}/services/collector/event", cfg_str(c, "url")))
        .header(
            "authorization",
            format!("Splunk {}", spec.secret.as_deref().unwrap_or("")),
        )
        .header("content-type", "application/json")
        .body(body);
    send(req).await.map_err(|e| e.1)
}

fn otlp_attr(k: &str, v: &str) -> Value {
    json!({"key": k, "value": {"stringValue": v}})
}

/// OTLP/HTTP `ExportLogsServiceRequest` (JSON encoding) for a batch.
pub fn otlp_body(org_id: &str, events: &[Value]) -> Value {
    let records: Vec<Value> = events
        .iter()
        .map(|e| {
            let nanos = e["ts_micros"].as_i64().unwrap_or(0).saturating_mul(1000);
            let (num, text) = match e["outcome"].as_str() {
                Some("failure") => (17, "ERROR"),
                Some("denied") => (13, "WARN"),
                _ => (9, "INFO"),
            };
            let mut attrs = Vec::new();
            for k in [
                "event_id", "event", "category", "outcome", "actor", "actor_id", "target",
                "ip", "user_agent", "request_id", "method", "path", "hash",
            ] {
                if let Some(s) = e[k].as_str() {
                    attrs.push(otlp_attr(&format!("rigel.audit.{k}"), s));
                }
            }
            attrs.push(json!({"key": "rigel.audit.seq", "value": {"intValue": e["seq"].to_string()}}));
            attrs.push(json!({"key": "http.response.status_code", "value": {"intValue": e["status"].to_string()}}));
            json!({
                "timeUnixNano": nanos.to_string(),
                "observedTimeUnixNano": nanos.to_string(),
                "severityNumber": num,
                "severityText": text,
                "body": {"stringValue": e["event"].as_str().unwrap_or("audit")},
                "attributes": attrs,
            })
        })
        .collect();
    json!({"resourceLogs": [{
        "resource": {"attributes": [
            otlp_attr("service.name", "rigel-server"),
            otlp_attr("rigel.org_id", org_id),
        ]},
        "scopeLogs": [{"scope": {"name": "rigel.audit"}, "logRecords": records}],
    }]})
}

/// OTLP logs to `<url>/v1/logs`.
pub async fn otlp(client: &Client, spec: &SinkSpec, events: &[Value]) -> Result<(), String> {
    let body = otlp_body(&spec.org_id.to_string(), events).to_string();
    let mut req = client
        .post(format!("{}/v1/logs", cfg_str(&spec.config, "url")))
        .header("content-type", "application/json")
        .body(body);
    if let Some(t) = spec.secret.as_deref().filter(|t| !t.is_empty()) {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    send(req).await.map_err(|e| e.1)
}

/// Object key for a batch: `<prefix><org>/<yyyy>/<mm>/<dd>/<first-seq>-<last-seq>.ndjson`.
pub fn s3_key(
    prefix: &str,
    org: &str,
    events: &[Value],
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let seq = |e: Option<&Value>| e.and_then(|e| e["seq"].as_i64()).unwrap_or(0);
    let prefix = prefix.trim_matches('/');
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    format!(
        "{prefix}{org}/{}/{:020}-{:020}.ndjson",
        now.format("%Y/%m/%d"),
        seq(events.first()),
        seq(events.last())
    )
}

/// PUT one NDJSON object (path-style addressing) signed with SigV4.
pub async fn s3(client: &Client, spec: &SinkSpec, events: &[Value]) -> Result<(), String> {
    let c = &spec.config;
    let creds: Value = serde_json::from_str(spec.secret.as_deref().unwrap_or("{}"))
        .map_err(|_| "bad credentials".to_string())?;
    let creds = AwsCreds {
        access_key_id: creds["access_key_id"].as_str().unwrap_or("").to_string(),
        secret_access_key: creds["secret_access_key"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        session_token: creds["session_token"].as_str().map(String::from),
    };
    let now = chrono::Utc::now();
    let key = s3_key(cfg_str(c, "prefix"), &spec.org_id.to_string(), events, now);
    let endpoint =
        url::Url::parse(cfg_str(c, "endpoint")).map_err(|_| "bad endpoint".to_string())?;
    let host = match (endpoint.host_str(), endpoint.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => return Err("bad endpoint".into()),
    };
    let base_path = endpoint.path().trim_end_matches('/');
    let canonical_uri = format!("{base_path}/{}/{key}", cfg_str(c, "bucket"));
    let mut body = String::new();
    for e in events {
        body.push_str(&e.to_string());
        body.push('\n');
    }
    let payload_hash = mac::sha256_hex(body.as_bytes());
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let mut headers = vec![
        ("host".to_string(), host),
        ("x-amz-content-sha256".to_string(), payload_hash.clone()),
        ("x-amz-date".to_string(), amz_date.clone()),
        (
            "content-type".to_string(),
            "application/x-ndjson".to_string(),
        ),
    ];
    if let Some(t) = &creds.session_token {
        headers.push(("x-amz-security-token".to_string(), t.clone()));
    }
    let auth = mac::authorization(
        &creds,
        &SignInput {
            method: "PUT",
            canonical_uri: &canonical_uri,
            canonical_query: "",
            headers: &headers,
            payload_hash: &payload_hash,
            amz_date: &amz_date,
            region: cfg_str(c, "region"),
            service: "s3",
        },
    );
    let url = format!("{}{canonical_uri}", endpoint.origin().ascii_serialization());
    let mut req = client.put(url);
    for (k, v) in headers.iter().filter(|(k, _)| k != "host") {
        req = req.header(k.as_str(), v.as_str());
    }
    send(req.header("authorization", auth).body(body))
        .await
        .map_err(|e| e.1)
}
