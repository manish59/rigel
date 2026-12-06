//! `pm.logs` and `pm.traces` against fakes of the Loki, Elasticsearch, Jaeger and Tempo HTTP APIs.

mod common;

use std::time::Duration;

use common::{ctx, hub, write};
use serde_json::{Value, json};
use wiremock::matchers::{
    body_partial_json, header, method, path, query_param, query_param_contains,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn run(
    h: &rigel_integrations::Integrations,
    kind: &str,
    arg: Value,
) -> Result<Value, String> {
    h.dispatch(kind, arg, Duration::from_secs(5)).await
}

#[tokio::test]
async fn loki_query_sends_logql_a_window_and_the_tenant_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/loki/api/v1/query_range"))
        .and(query_param("query", "{app=\"api\"} |= \"order\""))
        .and(query_param("direction", "backward"))
        .and(query_param("limit", "50"))
        .and(header("authorization", "Bearer tok123"))
        .and(header("x-scope-orgid", "tenant-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "success", "data": {"resultType": "streams", "result": [
            {"stream": {"app": "api"}, "values": [["1700000000000000000", "{\"level\":\"info\",\"msg\":\"order 7 created\"}"]]}]}})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/loki.toml",
        &format!(
            "kind = \"loki\"\nurl = \"{}\"\ntoken_var = \"TOKEN\"\norg_id = \"tenant-a\"\n",
            server.uri()
        ),
    );
    let h = hub(ctx(dir.path()));
    let lines = run(&h, "logs", json!({"op": "query", "conn": "loki", "spec": {"query": "{app=\"api\"} |= \"order\"", "since": "10m", "limit": 50}})).await.unwrap();
    assert_eq!(lines[0]["fields"]["level"], "info");
    assert_eq!(lines[0]["fields"]["app"], "api");
    assert!(
        lines[0]["line"]
            .as_str()
            .unwrap()
            .contains("order 7 created")
    );

    // The window is [now - 10m, now]: start and end in nanoseconds.
    let req = &server.received_requests().await.unwrap()[0];
    let q: std::collections::HashMap<_, _> = req.url.query_pairs().into_owned().collect();
    let (s, e): (u128, u128) = (q["start"].parse().unwrap(), q["end"].parse().unwrap());
    assert!(
        e > s && (e - s) / 1_000_000_000 >= 600 && (e - s) / 1_000_000_000 < 605,
        "{s} {e}"
    );
}

#[tokio::test]
async fn loki_error_scan_appends_an_error_filter_and_no_selector_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(path("/loki/api/v1/query_range"))
        .and(query_param_contains("query", "|~"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"result": []}})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/loki.toml",
        &format!("kind = \"loki\"\nurl = \"{}\"\n", server.uri()),
    );
    let h = hub(ctx(dir.path()));
    let r = run(
        &h,
        "logs",
        json!({"op": "errors", "conn": "loki", "spec": {"query": "{app=\"api\"}"}}),
    )
    .await
    .unwrap();
    assert_eq!(r, json!([]));
    let e = run(
        &h,
        "logs",
        json!({"op": "query", "conn": "loki", "spec": {}}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("LogQL"), "{e}");
}

#[tokio::test]
async fn elasticsearch_query_uses_simple_query_string_a_time_range_and_basic_auth() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/app-logs-*/_search"))
        .and(header("authorization", "Basic ZWxhc3RpYzpwdw==")) // elastic:pw
        .and(body_partial_json(json!({"size": 200, "query": {"bool": {"must": [{"simple_query_string": {"query": "order AND 7"}}]}}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"hits": {"hits": [
            {"_source": {"@timestamp": "2025-01-01T00:00:00Z", "message": "order 7 created", "level": "info", "trace_id": "abc"}}]}})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/es.toml",
        &format!(
            "kind = \"elasticsearch\"\nurl = \"{}\"\nindex = \"app-logs-*\"\nuser = \"elastic\"\npassword_var = \"ES_PASSWORD\"\n",
            server.uri()
        ),
    );
    let h = hub(ctx(dir.path()));
    let l = run(
        &h,
        "logs",
        json!({"op": "query", "conn": "es", "spec": {"query": "order AND 7"}}),
    )
    .await
    .unwrap();
    assert_eq!(l[0]["line"], "order 7 created");
    assert_eq!(l[0]["fields"]["trace_id"], "abc");
    let body: Value =
        serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert!(body["query"]["bool"]["filter"][0]["range"]["@timestamp"]["gte"].is_u64());
}

#[tokio::test]
async fn elasticsearch_accepts_a_query_dsl_object_and_opensearch_works_too() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/logs/_search"))
        .and(body_partial_json(
            json!({"query": {"bool": {"must": [{"term": {"trace_id": "abc"}}]}}}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"hits": {"hits": []}})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/os.toml",
        &format!(
            "kind = \"opensearch\"\nurl = \"{}\"\nindex = \"logs\"\n",
            server.uri()
        ),
    );
    let h = hub(ctx(dir.path()));
    let l = run(
        &h,
        "logs",
        json!({"op": "query", "conn": "os", "spec": {"query": {"term": {"trace_id": "abc"}}}}),
    )
    .await
    .unwrap();
    assert_eq!(l, json!([]));
    // And the error scan restricts to error-level documents.
    let _ = run(
        &h,
        "logs",
        json!({"op": "errors", "conn": "os", "spec": {}}),
    )
    .await;
    let reqs = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&reqs[1].body).unwrap();
    assert!(body.to_string().contains("level:(error OR ERROR"), "{body}");
}

#[tokio::test]
async fn backend_errors_name_the_backend_and_status() {
    let server = MockServer::start().await;
    Mock::given(path("/loki/api/v1/query_range"))
        .respond_with(ResponseTemplate::new(400).set_body_string("parse error at line 1"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/loki.toml",
        &format!("kind = \"loki\"\nurl = \"{}\"\n", server.uri()),
    );
    let h = hub(ctx(dir.path()));
    let e = run(
        &h,
        "logs",
        json!({"op": "query", "conn": "loki", "spec": {"query": "{bad"}}),
    )
    .await
    .unwrap_err();
    assert_eq!(e, "loki answered 400: parse error at line 1");
    // A trace backend is not a log backend.
    write(
        dir.path(),
        "connections/observability/jg.toml",
        &format!("kind = \"jaeger\"\nurl = \"{}\"\n", server.uri()),
    );
    let e = run(
        &h,
        "logs",
        json!({"op": "query", "conn": "jg", "spec": {"query": "x"}}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("loki, elasticsearch or opensearch"), "{e}");
}

#[tokio::test]
async fn jaeger_finds_by_service_operation_tag_and_by_trace_id() {
    let server = MockServer::start().await;
    let trace = json!({"data": [{"traceID": "0af7651916cd43dd8448eb211c80319c", "processes": {"p1": {"serviceName": "api"}, "p2": {"serviceName": "db"}}, "spans": [
        {"spanID": "a", "operationName": "POST /orders", "processID": "p1", "duration": 12000, "tags": [{"key": "http.status_code", "type": "int64", "value": 201}, {"key": "x-rigel-run-id", "value": "run-1"}]},
        {"spanID": "b", "operationName": "INSERT", "processID": "p2", "duration": 3000, "references": [{"refType": "CHILD_OF", "spanID": "a"}], "tags": [{"key": "error", "value": true}]}]}]});
    Mock::given(path("/api/traces"))
        .and(query_param("service", "api"))
        .and(query_param("operation", "POST /orders"))
        .and(query_param("tags", "{\"x-rigel-run-id\":\"run-1\"}"))
        .respond_with(ResponseTemplate::new(200).set_body_json(trace.clone()))
        .mount(&server)
        .await;
    Mock::given(path("/api/traces/0af7651916cd43dd8448eb211c80319c"))
        .respond_with(ResponseTemplate::new(200).set_body_json(trace))
        .mount(&server)
        .await;
    Mock::given(path("/api/traces/ffffffffffffffffffffffffffffffff"))
        .respond_with(ResponseTemplate::new(404).set_body_string("trace not found"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/jaeger.toml",
        &format!("kind = \"jaeger\"\nurl = \"{}\"\n", server.uri()),
    );
    let h = hub(ctx(dir.path()));

    let t = run(&h, "traces", json!({"op": "find", "conn": "jaeger", "spec": {"service": "api", "operation": "POST /orders", "tags": {"x-rigel-run-id": "run-1"}}})).await.unwrap();
    let spans = &t[0]["spans"];
    assert_eq!(spans[0]["service"], "api");
    assert_eq!(spans[0]["tags"]["http.status_code"], "201");
    assert_eq!(spans[0]["durationMs"], 12.0);
    assert_eq!(spans[1]["service"], "db");
    assert_eq!(spans[1]["error"], true);
    assert_eq!(spans[1]["parentId"], "a");

    let by_id = run(&h, "traces", json!({"op": "find", "conn": "jaeger", "spec": {"trace_id": "0af7651916cd43dd8448eb211c80319c"}})).await.unwrap();
    assert_eq!(by_id[0]["traceId"], "0af7651916cd43dd8448eb211c80319c");
    let none = run(&h, "traces", json!({"op": "find", "conn": "jaeger", "spec": {"trace_id": "ffffffffffffffffffffffffffffffff"}})).await.unwrap();
    assert_eq!(none, json!([]));
    let e = run(
        &h,
        "traces",
        json!({"op": "find", "conn": "jaeger", "spec": {"operation": "x"}}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("needs a `service`"), "{e}");
}

#[tokio::test]
async fn tempo_searches_by_tags_then_loads_each_trace() {
    let server = MockServer::start().await;
    Mock::given(path("/api/search"))
        .and(query_param(
            "tags",
            "service.name=api http.route=/orders/{id}",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"traces": [{"traceID": "abc123"}]})),
        )
        .mount(&server)
        .await;
    Mock::given(path("/api/traces/abc123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"batches": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "api"}}]},
            "scopeSpans": [{"spans": [{"spanId": "s1", "name": "GET /orders/{id}", "startTimeUnixNano": "1000000000", "endTimeUnixNano": "1020000000",
            "attributes": [{"key": "http.status_code", "value": {"intValue": "200"}}], "status": {}}]}]}]})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/tempo.toml",
        &format!("kind = \"tempo\"\nurl = \"{}\"\n", server.uri()),
    );
    let h = hub(ctx(dir.path()));
    let t = run(&h, "traces", json!({"op": "find", "conn": "tempo", "spec": {"service": "api", "tags": {"http.route": "/orders/{id}"}}})).await.unwrap();
    let sp = &t[0]["spans"][0];
    assert_eq!(t[0]["traceId"], "abc123");
    assert_eq!(sp["service"], "api");
    assert_eq!(sp["operation"], "GET /orders/{id}");
    assert_eq!(sp["durationMs"], 20.0);
    assert_eq!(sp["tags"]["http.status_code"], "200");
    assert_eq!(sp["error"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_correlates_a_request_with_its_logs_and_spans_by_trace_id() {
    use rigel_script::js::QuickJsEngine;
    use rigel_script::{
        Header, Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput, ScriptRequest,
        TestStatus, VariableScopes,
    };
    use std::sync::Arc;

    #[derive(Debug)]
    struct Host(Arc<rigel_integrations::Integrations>);
    impl ScriptHost for Host {
        fn integration(&self, kind: &str, arg: Value, t: Duration) -> Result<Value, String> {
            rigel_script::IntegrationService::call(&*self.0, kind, arg, t)
        }
    }

    let server = MockServer::start().await;
    let trace_id = "0af7651916cd43dd8448eb211c80319c";
    Mock::given(path("/loki/api/v1/query_range"))
        .and(query_param_contains("query", trace_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"result": [{"stream": {"app": "api"}, "values": [["1700000000000000000", "handled order trace_id=0af7651916cd43dd8448eb211c80319c"]]}]}})))
        .mount(&server)
        .await;
    Mock::given(path(format!("/api/traces/{trace_id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"traceID": trace_id, "processes": {"p1": {"serviceName": "api"}}, "spans": [
            {"spanID": "a", "operationName": "POST /orders", "processID": "p1", "duration": 1000, "tags": [{"key": "http.status_code", "value": 201}]}]}]})))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/observability/loki.toml",
        &format!("kind = \"loki\"\nurl = \"{}\"\n", server.uri()),
    );
    write(
        dir.path(),
        "connections/observability/jaeger.toml",
        &format!("kind = \"jaeger\"\nurl = \"{}\"\n", server.uri()),
    );
    let host = Arc::new(Host(hub(ctx(dir.path()))));
    let out = tokio::task::spawn_blocking(move || {
        let input = ScriptInput {
            phase: Phase::Test,
            variables: VariableScopes::default(),
            request: ScriptRequest { headers: vec![Header { key: "traceparent".into(), value: format!("00-{trace_id}-b7ad6b7169203331-01") }], ..Default::default() },
            response: None,
            info: ScriptInfo::default(),
        };
        QuickJsEngine
            .run_with_host(
                r#"
                pm.test("the app logged and traced the request", async () => {
                    const id = pm.traces.currentId();
                    await pm.logs.expectLine("loki", { query: `{app="api"} |= "${id}"`, contains: "handled order" }, { timeout: 2000, interval: 20 });
                    const span = await pm.traces.expectSpan("jaeger", { traceId: id, service: "api", attributes: { "http.status_code": 201 } });
                    pm.expect(span.operation).to.equal("POST /orders");
                });
                "#,
                &input,
                &Limits::default(),
                Some(host as Arc<dyn ScriptHost>),
            )
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(out.error, None);
    assert_eq!(
        out.tests[0].status,
        TestStatus::Passed,
        "{:?}",
        out.tests[0].error
    );
}
