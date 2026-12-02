# Spike: Tauri 2 (webview baseline)

Tauri 2.13, Vite 8, plain TypeScript (no UI framework, ~400 lines). Rust commands
call `rigel_engine` (`script_view`/`prepare`/`HttpClient::send`).
Measured on macOS 26.5 (WKWebView), Apple Silicon, **Low Power Mode on** and
other agents compiling concurrently (see caveats).

## Run

```sh
cd apps/spike-tauri
npm install
npm run build                    # frontend -> dist/ (embedded at compile time)
cd src-tauri
cargo run --release              # the app
cargo run --release -- --bench   # prints one JSON line, exits
# bundle: cd .. && npx tauri build --bundles app
```

(The Cargo project lives in `src-tauri/`, Tauri's idiomatic layout; the
`custom-protocol` feature is on by default so the release binary serves the
embedded frontend rather than the Vite dev URL.)

## Design

- Viewer: hand-written virtual list. The pretty-printed text and line-start
  offsets live in **Rust** (`Doc`); the webview keeps a pool of ~45 row elements
  and fetches 256-line chunks over IPC (binary `ipc::Response`, no JSON
  escaping), LRU-cached. 50 MB never enters the JS heap. Spacer height is
  capped at 10M px (browser element-height limits) and the scroll position is
  scaled to line number above that.
- Pretty-print: streamed `serde_transcode` (no `Value` tree) in
  `spawn_blocking`; first attempt with `Value` peaked at ~900 MB RSS.
- Tabs are plain data; only the active tab's viewer is live (docs per tab id in Rust).
- Frame time: `requestAnimationFrame` timestamp deltas in the webview during
  the scripted scroll. `scroll_work_p99_ms` is JS time to apply a scroll and
  re-render rows. `content_fill_*` is time from a scroll jump until real text
  (IPC chunk fetch) is on screen.
- RSS: `sysinfo` over the whole tree = app process + descendants + WebKit XPC
  helpers (`com.apple.WebKit.WebContent/GPU/Networking`) that did not exist at
  launch (they are launchd children, not process children, on macOS). Sums
  resident memory, so shared pages can be double-counted slightly.
- startup_ms: from start of `main()` to first rAF after the initial render
  (excludes dyld/exec time before `main`).
- idle_cpu_pct: whole tree CPU over 3 s idle (sysinfo); `idle_cpu_main_pct` = app process only.

## Bench results (release, 3 runs)

| metric | run 1 | run 2 | run 3 | median |
|---|---|---|---|---|
| startup_ms | 796 | 1623 | 1653 | 1623 |
| rss_mb_200_tabs (tree) | 212.5 | 212.1 | 210.8 | 212.1 |
| load_50mb_ms | 256 | 1132 | 1422 | 1132 |
| rss_mb_50mb (tree) | 308.5 | 308.0 | 306.6 | 308.0 |
| frame_p50_ms | 33 | 33 | 33 | 33 |
| frame_p99_ms | 41 | 45 | 45 | 45 |
| frame_max_ms | 46 | 56 | 52 | 52 |
| frame_p99_ms_during_requests | 50 | 46 | 39 | 46 |
| idle_cpu_pct (tree) | 1.06 | 0.91 | 1.06 | 1.06 |
| binary_mb | 9.24 | 9.24 | 9.24 | 9.24 |

Extras: main process alone RSS 102 MB (200 tabs) / 194 MB (50 MB doc), WebKit
helpers ~110 MB; idle CPU main alone 0.8%; `scroll_work_p99_ms` 1;
`content_fill_p99_ms` 11 / 19 / 25 (max 25-37); `raf_baseline_p50_ms` 33;
doc = 50.15 MB, 3.04M lines; 300/300 requests OK.

Median JSON:

```json
{"framework":"tauri","startup_ms":1622.76,"rss_mb_200_tabs":212.09,"load_50mb_ms":1132,"rss_mb_50mb":307.95,"frame_p50_ms":33,"frame_p99_ms":45,"frame_max_ms":52,"frame_p99_ms_during_requests":46,"idle_cpu_pct":1.06,"binary_mb":9.24}
```

### Caveats (read before comparing)

- **Frame cadence is capped at 30 Hz here**: an empty rAF loop also measures 33 ms
  (`raf_baseline_p50_ms`). The machine was in Low Power Mode, which makes WebKit
  throttle rAF. So p50 = 33 is the platform floor, not render cost; the actual
  scripted work is about 1 ms per frame. Re-run on AC with Low Power off for 16.7 ms.
- Run 1 vs runs 2-3 differ 3-5x in startup/load because other agents were
  building Rust at the same time. Run 1 (quiet machine) is probably closest to truth:
  ~0.8 s startup, ~0.26 s load.
- The 50 MB figure is by bytes (50.15 MB pretty), which gives 3.0M lines.

## Build

- Clean release build (`cargo build --release`, fresh `target/`, includes
  reqwest/rustls/rquickjs/tauri): **5 m 27 s** (machine under load).
- Binary: 9.24 MB (stripped, thin LTO). `.app` bundle 9.3 MB.

## Notes

- Hard: nothing blocking. Gotcha: plain `cargo build --release` points at the
  Vite dev URL unless the `custom-protocol` feature is on (blank window, no
  error). On macOS the WebKit processes are not children of the app, so tree
  RSS needs name-based discovery.
- Sync Tauri commands run on the main thread; every command that touches big
  data must be `async`/`spawn_blocking` or it stalls the UI.
- API/docs: Tauri 2 is stable and well documented; v3 alpha exists. IPC raw
  binary responses made the huge-body design workable.
- Text editing: a webview can host CodeMirror 6 (a real editor, virtualized,
  IME and a11y included); not used here. Accessibility comes free with the DOM.
- Windows (WebView2) is solid; Linux uses WebKitGTK, which is notably slower
  and less consistent (GPU compositing quirks, older WebKit versions on LTS
  distros, requires libwebkit2gtk at runtime). Not tested in this spike.
- Idiomatic: yes, except no Tauri CLI project scaffold beyond config.
- No screenshot: window sat behind other windows and screen-recording
  permission was not verified.
