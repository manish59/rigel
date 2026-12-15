# 8. Import, export, proxy and load

Bring your existing Postman collections, cURL commands and OpenAPI specs; take them out again;
send traffic through a proxy or watch what your app calls; and check how the API holds up under
load.

Example: [`examples/tutorials/08-import-export-load`](../../examples/tutorials/08-import-export-load)

```sh
cd examples/tutorials/08-import-export-load
rigel mock --from api.yaml --port 4010        # terminal 1
rigel run . -e local --trust                  # terminal 2: 2 requests, 3 tests
```

## Import

Import into a **new folder next to** your collection, not inside it: a sub-folder of a
collection is one of its folders.

```sh
rigel import products.postman_collection.json ../from-postman
rigel import create-product.curl ../from-curl
rigel import api.yaml ../from-openapi
```

```text
Imported 2 request(s) into ../from-postman
Imported 1 request(s) into ../from-curl
Imported 2 request(s) into ../from-openapi
```

The format is detected: Postman v2.0/v2.1 collections and environments, OpenAPI 3.x and
Swagger 2.0, HAR, Insomnia, Bruno, cURL. Postman test scripts come along, and most run as they are
([differences from Postman](../file-format.md#differences-from-postman)):

```sh
cd ../from-postman && rigel run . --trust
```

```text
→ Create product
  POST http://127.0.0.1:4010/products [201 Created, 47 B, 0 ms]
  ✓ created

                executed  failed
  iterations           1       0
  requests             2       0
  tests                3       0
```

The cURL import becomes an ordinary request file:

```toml
name = "POST /products"
seq = 1
method = "POST"
url = "http://127.0.0.1:4010/products"

[[headers]]
key = "Content-Type"
value = "application/json"

[[headers]]
key = "X-Trace"
value = "tutorial"

[body]
type = "json"
text = '{"name": "Chair", "price": 45}'
```

An imported collection is not trusted (its scripts don't run) until you `rigel trust` it.
**Desktop:** **Import collection…** (Cmd+Shift+I), or **Import cURL from clipboard**.

## Export

```sh
rigel export . --format postman -o ../products.postman.json
rigel export . --format postman-env --env local -o ../local.postman_environment.json
rigel export . --format openapi -o ../openapi.json
rigel export . --format curl --env local
```

```text
Exported to ../products.postman.json
warning: 1 environment(s) are not part of a Postman collection; export each with the postman-env format
```

```text
#!/bin/sh
# Tutorial 08: Products
# variables resolved against environment "local"

# 01 List products
curl -L 'http://127.0.0.1:4010/products'
...
warning: request "01 List products": scripts cannot be expressed in curl and were dropped
```

Other formats: `har`, `openapi-yaml`, `insomnia`, `bruno`. **Desktop:** **Export collection…**
(Cmd+Shift+E); **Copy request as cURL** and **Generate code for this request…** (22 languages)
for one request.

## Proxies

Rigel uses `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` from the environment by
default, like curl:

```sh
HTTP_PROXY=http://127.0.0.1:9 rigel send GET http://127.0.0.1:4010/products
```

```text
Error: error sending request: client error (Connect): tcp connect error: Connection refused (os error 61)
```

(No proxy listens on port 9, so the request fails: the proxy setting was used.) With
`NO_PROXY=127.0.0.1` the same command goes direct. A request can choose its own proxy (HTTP,
HTTPS or SOCKS5) in its network settings (ignored while the collection is untrusted):

```toml
[settings.network.proxy]
mode = "custom"            # system (default) | none | custom
url = "socks5://127.0.0.1:1080"
no_proxy = "localhost,.corp.example"
```

**Desktop:** **Settings…** for the app-wide proxy, client certificates and CA files.

## The interceptor: see what your app calls

**Desktop only** (**Proxy: open interceptor**, Cmd+Alt+P). It starts a forward proxy on
loopback; point your app at it (`HTTP_PROXY=http://127.0.0.1:<port>`) and every outgoing call is
listed. Plain HTTP is recorded in full (headers and bodies); HTTPS shows as a tunnel with host,
bytes and timing, because Rigel does not install a man-in-the-middle certificate
([ADR 0014](../decisions/0014-proxy-interceptor-without-mitm.md)). Per-host rules can pass,
block, delay or answer a call, and any exchange can be saved as a request.

## Load testing

```sh
rigel load . -e local --request "01 List products" --vus 5 --duration 3s \
  --threshold 'p95<200ms' --threshold 'error_rate<1%' --html ../load.html
```

```text
load test: load test  [PASSED]  Tutorial 08: Products on 127.0.0.1:4010
  duration 3.0s   vus peak 5   iterations 6780   seed 3280412573
  requests 6780   rps 2235.3   failed 0 (0.00%)   data in 801.2 KB
  latency  min 0.20ms  mean 2.05ms  p50 0.75ms  p90 4.99ms  p95 9.34ms  p99 20.7ms  max 52.1ms

  request                         count    fail       p50       p95       p99
  01 List products                 6780       0    0.75ms    9.34ms    20.7ms

  thresholds
  pass p95<200ms                    p95 < 200ms (measured 9.34ms)
  pass error_rate<1%                error_rate < 1.00% (measured 0.00%)
```

A failed threshold makes the exit code 1, so it works as a CI gate. `--folder` runs a folder as
a user journey; `--stage 30s:50 --stage 1m:50` ramps; `--rate 200/s` switches to a fixed arrival
rate; `--data users.csv` gives each virtual user its own row. Rigel asks before loading a
non-local host (`-y` to confirm). More: [load-testing.md](../load-testing.md).
**Desktop:** **Load test: performance test a request, folder or collection** (Cmd+Alt+L).

Back to the [tutorial index](README.md).
