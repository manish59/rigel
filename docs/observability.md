# Log and trace assertions: `rigel.logs` and `rigel.traces`

An API that returns `201` can still log an error, drop a span, or lose the trace id.
`rigel.logs` and `rigel.traces` ask the systems the app writes to what it actually emitted for
your request.

| Need | Backends |
|---|---|
| Logs | Grafana Loki (LogQL), Elasticsearch, OpenSearch |
| Traces | Jaeger query API, Grafana Tempo (OTLP JSON) |

## Connections

One file per backend in `observability/`:

```toml
# observability/loki.toml
kind = "loki"
url = "http://localhost:3100"
# org_id = "tenant-a"          # X-Scope-OrgID
# token_var = "LOKI_TOKEN"     # bearer token from a secret
# user = "elastic"; password_var = "ES_PASSWORD"   # basic auth
# headers = { "X-Custom" = "{{value}}" }
```

```toml
# observability/es.toml
kind = "elasticsearch"          # or opensearch
url = "http://localhost:9200"
index = "app-logs-*"
time_field = "@timestamp"       # default
message_field = "message"       # default: message, log, msg
```

```toml
# observability/jaeger.toml     (kind = "tempo" for Grafana Tempo)
kind = "jaeger"
url = "http://localhost:16686"
```

Secrets are named (`*_var`), never written in the file, and resolved like database
passwords (run variables, keychain, environment).

## Correlating a request with what the app emitted

Run with `--correlate` (or `correlate` in run settings) and Rigel adds to every request:

* `traceparent: 00-<trace-id>-<span-id>-01` (W3C Trace Context), a fresh trace id per request;
* `x-rigel-run-id: <run id>`, the same for the whole run.

An app instrumented with OpenTelemetry continues that trace, so the trace id appears in its
spans and (with the usual log correlation) in its logs. A header you set yourself is kept.
In a test script, `rigel.traces.currentId()` returns the request's trace id.

## Logs

```js
rigel.test("the order was logged, without errors", async () => {
  const id = rigel.traces.currentId();
  // Loki: LogQL. Elasticsearch: a simple query string, or a query-DSL object.
  await rigel.logs.expectLine("loki",
    { query: `{app="api"} |= "${id}"`, contains: "order created", fields: { level: "info" } },
    { timeout: 10000 });

  await rigel.logs.expectNoErrors("loki", { query: `{app="api"}`, since: "1m" });

  const lines = await rigel.logs.query("es", { query: { term: { trace_id: id } }, limit: 50 });
});
```

`spec` fields: `query`, `since` (`"90s"`, `"15m"`, `"2h"`, `"1d"` ago, or an epoch in
milliseconds; default 15 minutes), `until`, `limit` (default 200), and for `expectLine`
`contains`, `matches` (regex) and `fields` (exact match on labels / JSON fields of the
line). Lines come back newest first as `{ts, line, fields}`; a JSON log line is parsed into
`fields` and Loki labels are merged in.

`expectLine` polls (through `rigel.eventually`) because logs ship asynchronously.
`expectNoErrors` fails when the window holds error-level lines (Loki: lines matching
error/fatal/panic/exception/critical; Elasticsearch: `level`, `log.level` or `severity` of
error or worse) and quotes the first one.

## Traces

```js
rigel.test("the API span carries the status", async () => {
  const span = await rigel.traces.expectSpan("jaeger", {
    traceId: "current",                       // this request's trace
    service: "api",
    attributes: { "http.status_code": 201 },  // compared as strings
  }, { timeout: 10000 });
  rigel.expect(span.durationMs).to.be.below(500);

  const found = await rigel.traces.find("tempo", { service: "api", operation: "POST /orders" });
});
```

`find` returns `[{traceId, spans: [{spanId, parentId, service, operation, durationMs, tags,
error}]}]`, the same shape for Jaeger and Tempo. Search keys: `traceId` (`"current"` for the
request's own), `service`, `operation`, `tags` / `attributes`, `since`, `limit`,
`minDurationMs`. Jaeger needs a `service` or a `traceId`; Tempo searches by tags
(`service.name`, `name`, your attributes) and then loads each trace (up to 10).
`expectSpan` also accepts `error: true|false`.

Python: `rigel.logs.expect_line(conn, spec, timeout=...)`, `expect_no_errors`, `query`,
`rigel.traces.find`, `expect_span`, `current_id()`.

## Safety

Backends are only queried; nothing is written. Restricted (untrusted) collections cannot use
these calls. Requests go through the run's network policy guard. Timeline steps record the
connection and the query text, never the returned lines.
