# Scale budgets

Rigel must stay fast with thousands of collections, never hang, and work on a machine with
2 GB of RAM. This page lists the budgets (`docs/perf/budgets.toml`), how they are measured
(`scripts/bench-scale.sh`, see `docs/TESTING_STRATEGY.md`) and the latest numbers.

## Machine and conditions

- Apple M1 Max, 10 cores, 32 GB, macOS 26.5, rustc 1.100.1, release profile (fat LTO).
- Measured on 2026-12-03 **while other lanes compiled on the same machine** (load average
  100 to 190). Wall-clock times are therefore 2 to 6x slower than on an idle machine and noisy;
  CPU time, memory and frame times are reliable. Compare before and after on the same machine.
- Desktop memory is the macOS physical footprint (what Activity Monitor shows); CLI memory is the
  peak RSS (`getrusage`).

## Fixtures (`scripts/gen-scale-fixtures.sh`)

| Fixture | Size |
|---|---|
| `coll10k`, `coll50k`: 10,000 / 50,000 requests, 5 folder levels, long names, JSON / form / GraphQL bodies, bearer / basic / API-key auth, test scripts on every 3rd, pre-request on every 7th | 41 MB / 197 MB on disk |
| `monorepo`: 1,000 collections x 50 requests under `services/team-XX/...`, plus source and `node_modules` noise | 223 MB, 52k files |
| `environments/big.toml` and `env5k.toml`: 5,000 variables | |
| `responses/`: 1 MB, 50 MB, 200 MB pretty JSON (deeply nested) and a 50 MB single-line JSON | 310 MB |
| `data100k.csv`: 100,000 rows | |

## Results (before = `main` at f3365fa, after = this branch)

### CLI

| Scenario | Before | After | Budget |
|---|---|---|---|
| Load 10k requests | 4.2 s (0.5 s CPU), 66 MB | 3.2 s, 95 MB (boxed loader; see note) | 1 s, 150 MB |
| Load 50k requests | 6.4 to 10.3 s, 203 MB footprint / 212 MB RSS | 2.5 to 3.5 s, 233 MB footprint | 5 s, 400 MB |
| Run 10k requests, 5,000-variable env, scripts trusted | 106 s, 134 MB | 156 s*, 142 MB | 150 MB, flat |
| Same with stored responses (`--save-responses all`, 8 KiB each) | 98 s, 167 MB | 208 s*, 139 MB | 150 MB |
| 100,000 data rows | 95 s, **416 MB** | 203 s*, **207 MB** | 150 MB |
| Run all 1,000 collections (`--parallel 4`, 50k requests) | n/a | 51 s, 61 MB | 400 MB |
| `rigel clone` of the 1,000-collection repo | 20 s, 60 MB | 11.6 s, 58 MB | 30 s |
| Processes killed (OOM) | 0 | 0 | 0 |

The 2 GB check (CLI scenarios in `docker run --memory=2g --cpus=2`) did not run on this machine:
the Docker daemon stopped responding during the Linux build. The worst CLI peak measured here is
416 MB before and 207 MB after (100k data rows), far below 2 GB; `.github/workflows/bench.yml`
runs the check on Linux.

\* The after runs happened under a heavier load (average 190 against 125); per request the runner
is unchanged.

Note: the CLI "after" binary was built before the loader's final form; it boxed every parsed
request and peaked at 370 MB on 50k. The final loader writes each request once, into its place in
the tree (233 MB footprint for 50k, measured with `rigel_model::fs::load_collection` directly).

### Desktop (`rigel-desktop --bench-scale`, before)

| Scenario | 10k cold | 10k warm | 50k cold | 50k warm | Budget |
|---|---|---|---|---|---|
| Startup to first frame | 390 ms | 415 ms | 322 ms | 246 ms | 1 s |
| Open collection (sidebar ready) | 557 ms | 243 ms | 5.6 s | **2.6 s** | 1 s cold 10k, 300 ms warm 10k, 1 s warm 50k |
| Footprint after open | 91 MB | 93 MB | 105 MB | 122 MB | 200 MB (10k), 400 MB (50k) |
| Sidebar filter, per keystroke (max) | 34 ms | 47 ms | **167 ms** | **167 ms** | 100 ms |
| Filter, full query (max) | 50 ms | 50 ms | **200 ms** | **201 ms** | 100 ms |
| Expand every folder (10,340 / 50,340 rows) | 33 ms | 33 ms | 33 ms | 33 ms | 150 ms |
| Tree scroll, worst frame | 17.7 ms | 17.7 ms | 17.7 ms | 17.7 ms | 100 ms |
| Open a request tab (max of 50) | 34 ms | 34 ms | 40 ms | 34 ms | 100 ms |
| Switch tabs (p99 of 100) | 34 ms | 34 ms | 34 ms | 34 ms | 50 ms |
| Footprint with 50 tabs | 79 MB | 83 MB | 169 MB | 159 MB | 400 MB |
| Idle CPU | 1.4 % | (after responses) | 1.4 % | 3.8 % | 1 % |
| UI stalls > 250 ms | 0 | 0 | 0 | 0 | 0 |

Responses (10k warm, before):

| Response | Shown | Peak footprint | Scroll worst frame | Find "customer" | Raw view switch | After clearing |
|---|---|---|---|---|---|---|
| 1 MB | 82 ms | 87 MB | 17.7 ms | 2 ms | 27 ms | 90 MB |
| 50 MB | 800 ms | 210 MB | 17.7 ms | 19 ms (+55 MB copy) | 27 ms | 331 MB |
| 50 MB, one line | 748 ms | 477 MB | 17.7 ms | 48 ms (+100 MB) | 31 ms | 646 MB |
| 200 MB | 3.6 s | **1,073 MB** | 17.7 ms | 229 ms (+236 MB) | 17 ms | **1,309 MB** |

Frame times are capped by the 60 Hz display (16.7 ms); a step that needs two frames reads 33 ms.
The desktop "after" run could not be taken: the screen locked during the run and gpui draws no
frames on a locked screen (the script now detects this and says so). Run
`PARTS=desktop scripts/bench-scale.sh` on an unlocked machine to fill this in.

## What was fixed

| Area | Problem | Fix |
|---|---|---|
| `rigel-model` load | Request files read one by one (open/read ~75 % of load time) | Files read on up to 8 threads, parsed in walk order straight into the final tree (no second copy); same result and same first error as before. 50k: 2 to 3x faster |
| `rigel-model` legacy migration (runs before every desktop open) | An extra `lstat` per file on the whole tree | Uses the directory entry's type |
| `rigel-cli` run | The JSON summary (a full `serde_json::Value` of every result) was built even without `--report-json`, and written through a `String` | Built only for a JSON report, streamed to a buffered file: 100k rows 416 MB to 207 MB |
| `rigel-engine` HTTP body | Buffer started at 1 MiB and doubled: a 200 MB body peaked at 384 MB | Capacity from `Content-Length` (capped at the body limit) |
| Desktop JSON viewer search | Search kept a lowercase copy of the whole document | ASCII documents are searched in place (`memchr` + case-insensitive compare) |
| Desktop line index | Line starts grew by doubling; pretty text kept spare capacity | Exact capacity |
| Desktop Raw view | A second full document built even when the body was already the pretty text | Shares the document |
| Desktop Tree view | `Arc::from(doc.text)` ran on **every frame** (a 200 MB copy per frame on a big response); the tree kept a text copy even above its 24 MB limit; the tree model deep-cloned the parsed JSON | Copy once, none above the limit, share the parsed value |
| Desktop raw build | A finished raw document could be attached to a newer response (keeping the old body alive) | Dropped when the response changed |
| Sidebar filter | `fuzzy` allocated two lowercase strings per request per keystroke | Allocation-free ASCII path (same scores; tested against the general path) |
| Status bar | Counted requests by collecting a 50k-element `Vec` every frame | `WorkspaceIndex::request_count()` (no allocation) |
| Session restore, tab titles | Linear search of 50k requests per open tab | One path map |

## Known gaps (not fixed here)

- **Sidebar filter on 50k is 167 ms per keystroke** (budget 100 ms). `App::rebuild_rows`
  (`apps/rigel-desktop/src/app.rs:762`) calls `matches` from `has_match` and `count_matches` at
  every folder level, so each request is matched about depth + 2 times, and each call allocates
  `r.method.to_lowercase()` and `r.url.to_lowercase()`. Fix: one bottom-up pass that computes each
  folder's match count once (cache by folder path), and compare method and URL with an ASCII
  case-insensitive `contains`.
- **Warm open of 50k is 2.6 s** (budget 1 s). After the index loads, `revalidate`
  (`app.rs:646`) clones the whole index on the UI thread before stat-ing every file in the
  background. Hand the background job an `Arc` of the index instead.
- **A 200 MB response peaks at ~1 GB** before these fixes (body + pretty text + line index + raw
  copy + search copy). After the fixes the expected peak is body + text + index (~450 MB);
  measure it. `Resp` still keeps both the body bytes and the document (two copies for JSON that
  needed prettifying): keep only the document, or map the cached response file.
- **Memory after clearing a large response stays high** (1.3 GB after a 200 MB response). The
  benchmark now reports `*_resp_alive` / `*_doc_alive` (strong counts after clearing) to tell a
  leak from allocator retention.
- **Data runs keep every result** (`RunSummary::results`, ~1 KB per row): 100k rows use 207 MB.
  Share the per-request strings (`Arc<str>` for path, name, method, URL, folders) or let
  reporters stream results.
- **Scripts with a 5,000-variable environment cost ~12 ms CPU each**: `rigel-script` serializes
  every variable scope to JSON and evaluates the prelude for each script. Pass variables lazily
  or keep one QuickJS context per run.
- Test scripts copy the whole response body into a `String` (`crates/rigel-engine/src/single.rs:977`)
  and then into JSON for QuickJS.
- `RuntimeLog::headers` (`single.rs:210`) grows with every unique header value of a run.
- `rigel-workspace` walk does not skip `runs/` with run configurations or migrate legacy
  `*.ws.toml` like `rigel-model` does, so the sidebar and `rigel run` can disagree.
- Idle CPU is 1.4 to 3.8 % (budget 1 %): a ~3 Hz re-render (caret blink) runs even when nothing
  is focused.

## Binary size

Release, macOS arm64: `rigel` 106 MB unstripped / 88 MB stripped / 37 MB gzip;
`rigel-desktop` 123 MB / 102 MB / 42 MB. `__text` is 66 MB of the CLI. Attribution by symbol
(`nm`, approximate because LTO inlines across crates):

| Group | CLI | Desktop |
|---|---|---|
| std / core / alloc (mostly generic code instantiated by everything) | 11.4 MiB | 12.6 MiB |
| Python (RustPython, unicode_names2, malachite) | 9.1 MiB | 9.1 MiB |
| rigel crates | 8.1 MiB | 10.4 MiB |
| GUI (gpui, gpui-component, text, images) | - | 7.3 MiB |
| WASM plugins (wasmtime, cranelift, wasmparser, WASI) | 7.0 MiB | 6.9 MiB |
| serde / serde_json / toml | 4.4 MiB | 4.3 MiB |
| tokio / hyper / reqwest / h2 | 3.3 MiB | 3.8 MiB |
| MongoDB (mongodb, bson, hickory) | 3.0 MiB | 3.0 MiB |
| Kafka (librdkafka C + vendored OpenSSL) | 2.9 MiB | 2.9 MiB |
| Crypto (aws-lc, ring, rustls) | 2.0 MiB | 2.1 MiB |
| SQL (sqlx, tiberius, SQLite) | 1.5 MiB | 1.5 MiB |
| gRPC / protobuf | 1.3 MiB | 1.4 MiB |
| MCP server (rmcp) | 1.3 MiB | - |
| Messaging (AMQP, NATS, MQTT, Redis) | 1.3 MiB | 1.0 MiB |
| QuickJS | 0.8 MiB | 0.8 MiB |
| Unattributed C and runtime (exception tables, anonymous constants) | 19 MiB | 21.5 MiB |

Plan for a lean default build (`ext.capabilities`), largest first; each is a cargo feature that
is on in the release build today and can be turned off:

1. `python` (exists): -9 MiB. Already optional.
2. `plugins` (wasmtime): -7 MiB. Gate `rigel-plugin` in the engine and CLI; the desktop plugin
   panel shows "not in this build".
3. `mongodb`: -3 MiB, `kafka` (rdkafka + vendored OpenSSL, also the slowest C build): -3 MiB,
   `sql` (sqlx, tiberius): -1.5 MiB, `messaging` (AMQP, NATS, MQTT, Redis): -1.3 MiB. These are
   protocol dispatch points in `rigel-engine` and panels under
   `apps/rigel-desktop/src/panels/protocols/`.
4. One TLS provider: `rigel-grpc` enables both `ring` and `aws-lc-rs` for rustls; `sha2` 0.10
   and 0.11 are both linked.
5. `opt-level = "s"` for cold crates (protocol clients, wasmtime) via `[profile.release.package]`.

A lean build without Python, plugins, MongoDB, Kafka, SQL and messaging would be about 25 MiB
smaller (roughly 60 MB stripped CLI). The gating was not done here because it touches the
protocol panels another lane is editing.
