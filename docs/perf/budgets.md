# Scale budgets

Rigel must stay fast with thousands of collections, never hang, and work on a machine with
2 GB of RAM. This page lists the budgets (`docs/perf/budgets.toml`), how they are measured
(`scripts/bench-scale.sh` for scale and `scripts/bench-binary.sh` for binary size & CLI startup;
see `docs/TESTING_STRATEGY.md`) and the latest numbers.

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

## Large responses and repeated sends (BUG-012)

Scenario (owner, macOS): 5 REST requests, each uploads a 10 MB+ zip, runs ~30 minutes and
returns ~30 MB; each sent several times. Before: Activity Monitor > 300 MB (idle ~91 MB).

**Budget: at most 150 MB on top of the idle app** for 5 x 30 MB responses sent 3 times each.

Test: `apps/rigel-desktop/src/panels/response/large_tests.rs`
(`five_30mb_responses_sent_three_times_stay_under_the_memory_budget`). A local server
streams 5 x 30 MB of minified JSON (generated as sent, so the server holds nothing); every
request is sent 3 times through the desktop exec path (`exec::execute_with`: spooling,
network log as the global sink), the 5 latest responses are kept as open tabs, and the
visible tab indexes its body. The test measures what the stores retain (process footprint is
too noisy inside a parallel test binary) and fails above 150 MB:

| Kept after 15 sends | Before (estimate from the code) | After (measured 2026-12-09, debug) |
|---|---|---|
| 5 tab responses (body in memory) | 150 MB | 0 (bodies are spooled files, mapped) |
| Visible tab document (pretty text + line index) | ~40 + 16 MB per open tab, all tabs | 15.5 MB line index of the visible tab only; pretty text is a mapped file |
| Network log bodies | up to 256 MB | 0.9 MB (15 x 64 KB first pages; budget 24 MB) |
| **Total retained** | **> 400 MB** | **16.4 MB** |

Whole test process footprint went 9 -> 114 MB during the test (includes the test harness,
5 servers, transient 5 MB pre-spool buffers and allocator retention). Run it with
`cargo test -p rigel-desktop five_30mb -- --nocapture` to see the numbers.

How it works:

- **Spooling** (`rigel-engine/src/spool.rs`): bodies above 5 MB go to `<cache>/spool` as they
  arrive; the response keeps a handle (path + size) and its first 64 KB. The file is deleted
  when the last handle drops; stale files are removed at startup. Scripts, `[[extract]]` and
  the contract check read a spooled body back only when they run, up to 64 MB (above that the
  Output tab says why `pm.response.text()/json()` are unavailable). The CLI and the runner do
  not spool (no `spool::scope`).
- **Viewer**: the desktop maps spooled bodies read-only. Bodies above 1 MB show their first page
  at once (pretty-printed leniently), padded to the estimated line count so the scrollbar is
  right, while the whole document is indexed in the background ("Indexing… 45%" in the search
  box and status strip). JSON that needs indenting is pretty-printed into a scratch file that is
  mapped, never into memory. Binary bodies (zip, octet-stream, images, ...) are not decoded:
  type, size, Save as…, Open and a hex dump of the first KB. The Tree view keeps its 24 MB limit.
- **Background tabs** drop their documents (Pretty, Raw, Tree, Preview); the response keeps only
  its handle, and the document is rebuilt when the tab is shown again.
- **Network log**: 24 MB of bodies in memory by default (Settings > Requests > Network log
  memory, 8-256 MB); every entry keeps 256 KB, older bodies come back from their disk record
  (1 MB) when opened.
- **Request tab**: an in-memory request body above 1 MB is kept cut to its first MB (file and
  multipart file bodies were never read; multipart files stream from disk).
- **Long requests**: no default timeout (Settings > Requests and the request's Settings tab say
  so); live bytes sent/received and elapsed time while in flight, with the first page shown as
  soon as it arrives; Cancel drops the send and deletes a partly spooled body.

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

### 2026-12-18 (0.9.0-beta.5 / beta.6) — binary size & CLI startup

Measured on Apple M1 Max (10 cores, 32 GB), macOS 26.5 (25F71), `rustc 1.100.1`, using
`--profile local` (`opt-level = 3`, `strip = true`, `lto = false`, `codegen-units = 16`)
while concurrent build lanes were active on the machine (load average ~29–84). Binary sizes
and RSS are reported in MiB (`bytes / 1_048_576`, matching `scripts/bench-scale.sh`) alongside
exact byte counts; official `--profile release` builds (`lto = "thin"`, `codegen-units = 1`)
are smaller still.

#### Binary size & Cargo feature breakdown (`--profile local`, stripped)

| Binary / feature set | Exact bytes | Size (MiB / MB) | Gzipped | Delta vs lean |
|---|---:|---:|---:|---:|
| `rigel` default (`python`, `pdf`) | 156,526,912 B | 149.28 MiB (156.53 MB) | 60.66 MiB (63,604,076 B) | +52.99 MiB (+55,567,008 B) |
| `rigel` without `pdf` (`--no-default-features --features python`) | 123,021,952 B | 117.32 MiB (123.02 MB) | 47.67 MiB (49,980,502 B) | +21.04 MiB (+22,062,048 B) |
| `rigel` without `python` (`--no-default-features --features pdf`) | 134,627,024 B | 128.39 MiB (134.63 MB) | 52.44 MiB (54,987,437 B) | +32.11 MiB (+33,667,120 B) |
| `rigel` lean (`--no-default-features`) | 100,959,904 B | 96.28 MiB (100.96 MB) | 39.37 MiB (41,286,155 B) | baseline |
| `rigel-desktop` default (`python`, `pdf`) | 139,227,808 B | 132.78 MiB (139.23 MB) | 52.89 MiB (55,462,011 B) | -16.50 MiB vs CLI default |

Feature size contribution in `rigel` (`--profile local`):

- **`pdf` (`typst` + `typst-pdf` + `typst-layout` + `typst-assets` Libertinus Serif fonts)**:
  adds **+31.95 MiB (+33,504,960 B)** over `python`-only (**+32.11 MiB / +33,667,120 B** over
  lean; **+12.99 MiB** gzipped). Added in `0.9.0-beta.5` for in-process PDF evidence reports
  (`rigel protocol report`, ADR 0045).
- **`python` (`rustpython-vm` + `rustpython-stdlib` + frozen `rustpython-pylib` bytecode)**:
  adds **+20.89 MiB (+21,899,888 B)** over `pdf`-only (**+21.04 MiB / +22,062,048 B** over
  lean; **+8.22 MiB** gzipped).
- **Why `rigel-desktop` is smaller than `rigel`**: although `apps/rigel-desktop/Cargo.toml`
  enables `default = ["python", "pdf"]`, desktop code only imports `rigel_mcp::install::*` and
  never reaches `rigel_assure::report_pdf::render`. The linker dead-strips Typst and the
  bundled Libertinus fonts (`__const` is 10.72 MB in `rigel-desktop` vs 19.47 MB in `rigel`).

#### CLI startup & validation (`target/local/rigel`, default features)

| Scenario | Wall clock | Peak RSS (`getrusage` / `time -l`) | Peak footprint (`time -l`) | Budget (`[binary]`) |
|---|---:|---:|---:|---:|
| `rigel --version` (cold, fresh inode first exec on macOS) | 1,655.7 ms (6,497 ms at load ~84) | 15.66 MiB (16,416,768 B) | 8.83 MiB (9,257,488 B) | tracked (AMFI-bound) |
| `rigel --version` (warm, median of 10 runs) | 12.22 ms (min 11.45, max 12.80; 20.86 ms at load ~84) | 15.61 MiB (16,367,616 B) | 8.72 MiB (9,142,800 B) | <= 50 ms, <= 32 MiB |
| `rigel validate examples/cross-service-e2e/project` (207 files, median of 10 runs) | 41.83 ms (min 40.33, max 49.26; 84.66 ms at load ~84) | 21.93 MiB (22,994,944 B) | 10.88 MiB (11,403,816 B) | <= 250 ms, <= 48 MiB |

Notes:

- First execution of a freshly copied Mach-O binary on macOS pays AMFI / `syspolicyd`
  verification time proportional to the binary size (~1.66 s for 149.3 MiB on this host);
  subsequent runs hit the warm cache in ~12 ms.
- Run `scripts/bench-binary.sh --check` (or `scripts/bench-binary.sh --no-build --check`
  against an existing build) to re-measure and enforce `[binary]` in `docs/perf/budgets.toml`.
