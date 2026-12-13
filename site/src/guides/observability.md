# Logs and traces

An API that returns `201` can still log an error, drop a span or lose the trace id.
`rigel.logs` and `rigel.traces` ask the systems your app writes to what it really emitted for your
request.

| Need | Backends |
|---|---|
| Logs | Grafana Loki (LogQL), Elasticsearch, OpenSearch |
| Traces | Jaeger query API, Grafana Tempo |

## Connections

Add them from **Connections**, **+**, **Logs & traces**, or write the files:

```toml
# connections/observability/loki.toml
kind = "loki"
url = "http://localhost:3100"
# token_var = "LOKI_TOKEN"        # a secret, by name
```

```toml
# connections/observability/jaeger.toml     (kind = "tempo" for Grafana Tempo)
kind = "jaeger"
url = "http://localhost:16686"
```

## Link a request to what the app logged

Run with `--correlate`. Rigel adds a `traceparent` header (W3C Trace Context, a fresh trace id per
request) and `x-rigel-run-id` to every request. An app instrumented with OpenTelemetry continues
that trace, so the trace id appears in its spans and logs. In a test, `rigel.traces.currentId()`
returns the request's trace id.

```sh
rigel run . --correlate
```

## Check logs

```js
rigel.test("the order was logged, without errors", async () => {
  const id = rigel.traces.currentId();
  await rigel.logs.expectLine("loki",
    { query: `{app="api"} |= "${id}"`, contains: "order created" },
    { timeout: 10000 });
  await rigel.logs.expectNoErrors("loki", { query: `{app="api"}`, since: "1m" });
});
```

`expectLine` polls because logs ship asynchronously. `expectNoErrors` fails when the window holds
error-level lines and quotes the first one.

## Check traces

```js
rigel.test("the API span carries the status", async () => {
  const span = await rigel.traces.expectSpan("jaeger", {
    traceId: "current",
    service: "api",
    attributes: { "http.status_code": 201 },
  }, { timeout: 10000 });
  rigel.expect(span.durationMs).to.be.below(500);
});
```

Backends are only queried; nothing is written. A project you have not trusted cannot use these
calls.
