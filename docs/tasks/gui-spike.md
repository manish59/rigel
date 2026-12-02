# Task: desktop GUI framework spike (gpui vs iced vs Tauri)

Three agents build **the same prototype** in three frameworks so we can pick
Rigel's desktop UI framework from measurements, not opinions. Each agent owns
one framework. Rigel's #1 goal is *not bloated, ultra fast*, so the numbers
decide.

## You own
- `apps/spike-<framework>/` (a standalone Cargo project; Tauri may add its web
  frontend inside this directory)
- `docs/spikes/<framework>.md` (your results)

Do not edit anything else. The spike is **not** a workspace member: put an
empty `[workspace]` table in your `Cargo.toml` so Cargo treats it as its own
workspace. You may depend on the repo's crates by path
(`rigel-engine = { path = "../../crates/rigel-engine" }`, same for
`rigel-model`). Any dependencies you need are allowed. Prefer crates.io
releases; use a git dependency only if the framework is not published.

## The prototype (identical across frameworks)

Layout, styled like a modern API client (dark theme is fine):

```
┌──────────────┬───────────────────────────────────────────────────────┐
│ Collections  │ [tab][tab][tab]… (scrollable tab strip)                │
│  ▸ Users     ├───────────────────────────────────────────────────────┤
│    GET list  │ [GET ▾] [ https://… url input            ] [ Send ]    │
│    POST new  ├───────────────────────────────────────────────────────┤
│  ▸ Auth      │ Response  200 OK · 1.2 MB · 43 ms                      │
│              │  1 {                                                   │
│              │  2   "id": 1, …  (monospace, line numbers, virtualized)│
└──────────────┴───────────────────────────────────────────────────────┘
```

- **Sidebar:** load a collection from disk with `rigel_model::fs::load_collection`.
  Default `../../examples/spike-collection` if it exists, otherwise build a
  small in-memory one. Show it as a tree. Clicking a request opens it in a tab.
- **Tabs:** clicking opens or focuses a tab, with a close button. Many tabs
  must stay cheap: a tab is data, and only the active tab's view is rendered.
- **Request bar:** a method selector, an editable URL input, and a Send button.
  Send runs the request with `rigel_engine` (see
  `crates/rigel-engine/src/runner.rs` and `http.rs`) on a background thread or
  async runtime. **Never block the UI thread.**
- **Response viewer:** status line (status, size, time) plus the body,
  pretty-printed when it is JSON. Pretty-print off the UI thread. Show line
  numbers in a monospace font. The viewer **must be virtualized**: only lay
  out the visible lines, because a 50 MB body has about 2 million lines.

## Benchmark mode: `--bench` (required, automated, then exits)

Running the release binary with `--bench` must do the following without any
human input. It prints **one JSON line** to stdout, then exits:

1. `startup_ms`: process start to first frame presented.
2. Open **200 tabs** programmatically. Record `rss_mb_200_tabs`.
3. Generate a **50 MB pretty JSON** document in memory (an array of objects
   with nested fields; deterministic). Load it into the active tab's viewer
   as if it were a response. `load_50mb_ms` covers pretty-print/index plus
   the first frame showing it. Record `rss_mb_50mb`.
4. Scroll the viewer programmatically through **600 frames** (jump around:
   top, middle, bottom, and steady scrolling). Record frame times:
   `frame_p50_ms`, `frame_p99_ms`, `frame_max_ms`.
5. Fire **20 concurrent requests** through rigel-engine against a local
   server. You start your own tiny server in-process, e.g. with `tokio` and
   `hyper` or `axum`, on `127.0.0.1:0`. Keep rendering frames meanwhile and
   record `frame_p99_ms_during_requests`.
6. Idle for 3 s with nothing changing. Record `idle_cpu_pct` (process CPU
   time over wall time, via `getrusage`/`libc`, or `sysinfo`).

Output schema (all numbers):

```json
{"framework":"gpui","startup_ms":0,"rss_mb_200_tabs":0,"load_50mb_ms":0,"rss_mb_50mb":0,
 "frame_p50_ms":0,"frame_p99_ms":0,"frame_max_ms":0,"frame_p99_ms_during_requests":0,
 "idle_cpu_pct":0,"binary_mb":0}
```

`binary_mb` is the release binary size; for Tauri, the bundled app's main
binary. Measure RSS with `sysinfo` or `libc::getrusage` (`ru_maxrss` is in
bytes on macOS). Frame time is measured from the start of one frame to the
next as the framework presents it. If the framework cannot expose
present-time, measure the render or update callback interval and **document
how you measured it**.

## Results file `docs/spikes/<framework>.md`

- How to run it (`cd apps/spike-<fw> && cargo run --release`).
- The `--bench` JSON from **3 runs** plus their median.
- Release build time (clean) and binary size.
- Honest notes covering: what was hard, API stability and docs quality,
  text-editing capability (could it be a real code editor?), accessibility,
  Windows/Linux support status, and how idiomatic your solution is.
- If possible, a screenshot `docs/spikes/<framework>.png` taken with
  `screencapture -x` while the app shows a JSON response. Skip it if macOS
  screen-recording permission blocks it.

## Rules
- Release builds only for numbers (`--release`).
- Do your framework's idiomatic best; no artificial handicaps. A virtualized
  list widget from the framework's ecosystem (e.g. `gpui-component`'s list or
  editor) is allowed and encouraged.
- Don't add the spike to the root workspace and don't modify `crates/`.
- Time-box: if something blocks you for a long time, document it and ship what works.
