//! `pm.storage`, `pm.logs` and `pm.traces` against the real servers of the testenv stack
//! (S3-compatible RustFS, Loki, Jaeger). Opt-in: each test is `#[ignore]`d and needs
//! `RIGEL_TEST_SERVICES=1`; `scripts/test-services.sh test` sets it and the URLs
//! (`RIGEL_TEST_S3_URL`, `RIGEL_TEST_LOKI_URL`, `RIGEL_TEST_JAEGER_URL`, `RIGEL_TEST_OTLP_URL`).

mod common;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{ctx, hub, write};
use serde_json::{Value, json};

/// The tests here are `#[ignore]`d, so `cargo test` lists them as ignored. Asked for
/// (`--ignored`) without the stack, they fail rather than pass unrun (RIGEL-AUDIT-021).
fn enabled() -> bool {
    assert!(
        std::env::var("RIGEL_TEST_SERVICES").as_deref() == Ok("1"),
        "set RIGEL_TEST_SERVICES=1 with the testenv stack running (scripts/test-services.sh test)"
    );
    true
}

fn url(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_owned())
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn uniq(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        nanos() % 1_000_000_000
    )
}

async fn call(
    h: &rigel_integrations::Integrations,
    kind: &str,
    arg: Value,
) -> Result<Value, String> {
    h.dispatch(kind, arg, Duration::from_secs(15)).await
}

/// Retry `f` until it returns `Some` or `secs` pass (ingestion is asynchronous).
async fn poll<F, Fut>(secs: u64, mut f: F) -> Option<Value>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<Value>>,
{
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(v) = f().await {
            return Some(v);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    None
}

// ------------------------------------------------------------------ S3

fn s3_conn(secret_var: &str, writes: bool) -> String {
    format!(
        "kind = \"minio\"\nendpoint = \"{}\"\nregion = \"us-east-1\"\naccess_key = \"rigelminio\"\nsecret_key_var = \"{secret_var}\"\nallow_writes = {writes}\n",
        url("RIGEL_TEST_S3_URL", "http://127.0.0.1:19000")
    )
}

#[tokio::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
async fn s3_put_get_head_list_exists_delete_round_trip() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/storage/s3.toml",
        &s3_conn("S3_SECRET", true),
    );
    let mut c = ctx(dir.path());
    c.vars
        .environment
        .insert("S3_SECRET".into(), "rigelminio-secret".into());
    let h = hub(c);
    let prefix = uniq("live");
    let key = format!("{prefix}/a b+c.json");
    let s = |op: &str, extra: Value| {
        let mut a = json!({"op": op, "conn": "s3", "bucket": "rigel-test", "key": key});
        if let (Some(a), Some(e)) = (a.as_object_mut(), extra.as_object()) {
            a.extend(e.clone());
        }
        a
    };

    call(
        &h,
        "storage",
        s(
            "put",
            json!({"body": "{\"n\": 1}", "content_type": "application/json", "metadata": {"origin": "live"}}),
        ),
    )
    .await
    .unwrap();
    let got = call(&h, "storage", s("get", json!({}))).await.unwrap();
    assert_eq!(got["text"], "{\"n\": 1}", "{got}");
    assert_eq!(got["size"], 8, "{got}");
    assert!(
        got["contentType"]
            .as_str()
            .unwrap_or_default()
            .contains("json"),
        "{got}"
    );
    let head = call(&h, "storage", s("head", json!({}))).await.unwrap();
    assert_eq!(head["metadata"]["origin"], "live", "{head}");
    assert_eq!(
        call(&h, "storage", s("exists", json!({}))).await.unwrap(),
        json!(true)
    );

    // Binary body (base64 in, bytes out) and listing by prefix.
    let bin_key = format!("{prefix}/bytes.bin");
    call(
        &h,
        "storage",
        json!({"op": "put", "conn": "s3", "bucket": "rigel-test", "key": bin_key, "body": "AAEC/w==", "base64": true}),
    )
    .await
    .unwrap();
    let got = call(
        &h,
        "storage",
        json!({"op": "get", "conn": "s3", "bucket": "rigel-test", "key": bin_key}),
    )
    .await
    .unwrap();
    assert_eq!(got["base64"], "AAEC/w==", "{got}");
    let listed = call(
        &h,
        "storage",
        json!({"op": "list", "conn": "s3", "bucket": "rigel-test", "prefix": format!("{prefix}/")}),
    )
    .await
    .unwrap();
    let text = listed.to_string();
    assert!(
        text.contains("a b+c.json") && text.contains("bytes.bin"),
        "{listed}"
    );

    for k in [&key, &bin_key] {
        call(
            &h,
            "storage",
            json!({"op": "delete", "conn": "s3", "bucket": "rigel-test", "key": k}),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        call(&h, "storage", s("exists", json!({}))).await.unwrap(),
        json!(false)
    );
    let e = call(&h, "storage", s("get", json!({}))).await.unwrap_err();
    assert!(
        e.to_lowercase().contains("not found") || e.contains("404") || e.contains("NoSuchKey"),
        "{e}"
    );
}

#[tokio::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
async fn s3_wrong_secret_and_read_only_are_refused() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/storage/s3.toml",
        &s3_conn("S3_SECRET", false),
    );
    let mut c = ctx(dir.path());
    c.vars
        .environment
        .insert("S3_SECRET".into(), "not-the-secret".into());
    let h = hub(c);
    let e = call(
        &h,
        "storage",
        json!({"op": "list", "conn": "s3", "bucket": "rigel-test"}),
    )
    .await
    .unwrap_err();
    assert!(
        e.contains("403") || e.contains("Signature") || e.contains("Access"),
        "{e}"
    );
    let e = call(
        &h,
        "storage",
        json!({"op": "put", "conn": "s3", "bucket": "rigel-test", "key": "x", "body": "y"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("allow_writes") || e.contains("read-only"), "{e}");
}

// ------------------------------------------------------------------ Loki

#[tokio::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
async fn loki_query_finds_a_pushed_line_and_the_error_scan_flags_errors() {
    if !enabled() {
        return;
    }
    let loki = url("RIGEL_TEST_LOKI_URL", "http://127.0.0.1:13100");
    let app = uniq("rigel-live");
    let ts = nanos().to_string();
    let body = json!({"streams": [{"stream": {"app": app, "env": "testenv"}, "values": [
        [ts, "level=info msg=\"order 7 created\""],
        [(nanos() + 1).to_string(), "level=error msg=\"payment failed\""],
    ]}]});
    let r = reqwest::Client::new()
        .post(format!("{loki}/loki/api/v1/push"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 204, "{:?}", r.text().await);

    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/loki.toml",
        &format!("kind = \"loki\"\nurl = \"{loki}\"\n"),
    );
    let h = hub(ctx(dir.path()));
    let q = format!("{{app=\"{app}\"}}");
    let lines = poll(15, || async {
        let v = call(
            &h,
            "logs",
            json!({"op": "query", "conn": "loki", "spec": {"query": q, "since": "5m"}}),
        )
        .await
        .ok()?;
        (v.as_array().map_or(0, Vec::len) >= 2).then_some(v)
    })
    .await
    .expect("Loki never returned the pushed lines");
    assert!(lines.to_string().contains("order 7 created"), "{lines}");
    assert_eq!(lines[0]["fields"]["app"], app.as_str(), "{lines}");

    let errors = call(
        &h,
        "logs",
        json!({"op": "errors", "conn": "loki", "spec": {"query": q, "since": "5m"}}),
    )
    .await
    .unwrap();
    let errors = errors.as_array().cloned().unwrap_or_default();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0]["line"]
            .as_str()
            .unwrap()
            .contains("payment failed")
    );
}

// ------------------------------------------------------------------ Jaeger

#[tokio::test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh test"]
async fn jaeger_finds_an_otlp_span_by_trace_id_and_by_service() {
    if !enabled() {
        return;
    }
    let otlp = url("RIGEL_TEST_OTLP_URL", "http://127.0.0.1:14318");
    let jaeger = url("RIGEL_TEST_JAEGER_URL", "http://127.0.0.1:16686");
    let service = uniq("rigel-live-svc");
    let trace_id = format!(
        "{:032x}",
        nanos() ^ 0x5eed_0000_0000_0000_0000_0000_0000_0001
    );
    let now = nanos();
    let span = json!({"resourceSpans": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": service}}]},
        "scopeSpans": [{"scope": {"name": "rigel-live"}, "spans": [{
            "traceId": trace_id, "spanId": "00f067aa0ba902b7", "name": "POST /orders", "kind": 2,
            "startTimeUnixNano": (now - 30_000_000).to_string(), "endTimeUnixNano": now.to_string(),
            "attributes": [{"key": "http.route", "value": {"stringValue": "/orders"}}],
            "status": {"code": 2}
        }]}]
    }]});
    let r = reqwest::Client::new()
        .post(format!("{otlp}/v1/traces"))
        .header("content-type", "application/json")
        .body(span.to_string())
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);

    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/jaeger.toml",
        &format!("kind = \"jaeger\"\nurl = \"{jaeger}\"\n"),
    );
    let h = hub(ctx(dir.path()));
    let by_id = poll(15, || async {
        let v = call(
            &h,
            "traces",
            json!({"op": "find", "conn": "jaeger", "spec": {"trace_id": trace_id}}),
        )
        .await
        .ok()?;
        (v.as_array().is_some_and(|a| !a.is_empty())).then_some(v)
    })
    .await
    .expect("Jaeger never returned the trace by id");
    let sp = &by_id[0]["spans"][0];
    assert_eq!(by_id[0]["traceId"], trace_id.as_str(), "{by_id}");
    assert_eq!(sp["service"], service.as_str(), "{by_id}");
    assert_eq!(sp["operation"], "POST /orders", "{by_id}");
    assert_eq!(sp["tags"]["http.route"], "/orders", "{by_id}");
    assert_eq!(
        sp["error"], true,
        "an OTLP error status is an error span: {by_id}"
    );

    let by_service = call(
        &h,
        "traces",
        json!({"op": "find", "conn": "jaeger", "spec": {"service": service, "operation": "POST /orders", "since": "10m"}}),
    )
    .await
    .unwrap();
    assert!(by_service.to_string().contains(&trace_id), "{by_service}");
}

// ------------------------------------------------------------------ OpenSearch (`full` profile)

#[tokio::test]
#[ignore = "needs the testenv stack with OpenSearch; run with FULL=1 scripts/test-services.sh test"]
async fn opensearch_query_and_error_scan_over_indexed_documents() {
    if !enabled() {
        return;
    }
    // Only in the heavy profile: `FULL=1 scripts/test-services.sh test` (which skips it otherwise).
    let os = std::env::var("RIGEL_TEST_OPENSEARCH_URL")
        .expect("set RIGEL_TEST_OPENSEARCH_URL (FULL=1 scripts/test-services.sh test)");
    let index = uniq("rigel-live-logs");
    let now_ms = nanos() / 1_000_000;
    let http = reqwest::Client::new();
    // An app's log index maps its timestamp as a date (here: epoch millis or ISO 8601).
    let mapping = json!({"mappings": {"properties": {
        "@timestamp": {"type": "date", "format": "epoch_millis||strict_date_optional_time"},
        "level": {"type": "keyword"}, "app": {"type": "keyword"}, "message": {"type": "text"}}}});
    let r = http
        .put(format!("{os}/{index}"))
        .header("content-type", "application/json")
        .body(mapping.to_string())
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
    for (i, (level, msg)) in [("info", "order 7 created"), ("error", "payment failed")]
        .iter()
        .enumerate()
    {
        let doc = json!({"@timestamp": (now_ms + i as u128).to_string(), "level": level, "message": msg, "app": "rigel-live"});
        let r = http
            .post(format!("{os}/{index}/_doc?refresh=true"))
            .header("content-type", "application/json")
            .body(doc.to_string())
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{:?}", r.text().await);
    }
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/os.toml",
        &format!("kind = \"opensearch\"\nurl = \"{os}\"\nindex = \"rigel-live-logs-*\"\n"),
    );
    let h = hub(ctx(dir.path()));
    let lines = call(
        &h,
        "logs",
        json!({"op": "query", "conn": "os", "spec": {"query": "order created", "since": "5m"}}),
    )
    .await
    .unwrap();
    assert!(lines.to_string().contains("order 7 created"), "{lines}");
    assert!(!lines.to_string().contains("payment failed"), "{lines}");
    let errors = call(
        &h,
        "logs",
        json!({"op": "errors", "conn": "os", "spec": {"query": {"term": {"app": "rigel-live"}}, "since": "5m"}}),
    )
    .await
    .unwrap();
    assert!(errors.to_string().contains("payment failed"), "{errors}");
    let _ = http.delete(format!("{os}/{index}")).send().await;
}
