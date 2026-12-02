# GUI spike: gpui (+ gpui-component / gpui-kit)

Prototype in `apps/spike-gpui/`: collection sidebar (loaded via `rigel_model::fs`, falls
back to an in-memory demo collection), tab strip, method dropdown + URL input + Send
(rigel-engine `prepare` + `HttpClient::send` on a tokio runtime), virtualized JSON viewer
(`uniform_list`, line numbers, syntax colours, headers pane, copy). An in-process demo API
server (hyper) backs the sample collection so Send works offline. Screenshot: `gpui.png`.

## Run
```sh
cd apps/spike-gpui && cargo run --release            # the app
cd apps/spike-gpui && cargo run --release -- --bench # prints one JSON line
```
Requires a **nightly** toolchain (pinned via `rust-toolchain.toml`, see notes).
`examples/spike-collection` was absent in this worktree, so the in-memory collection was used.

## Bench (3 runs, release, macOS arm64, 60 Hz display, other agents building concurrently)
```
{"framework":"gpui","startup_ms":201.34,"rss_mb_200_tabs":84.39,"load_50mb_ms":113.75,"rss_mb_50mb":197.48,"frame_p50_ms":16.67,"frame_p99_ms":16.74,"frame_max_ms":16.79,"frame_p99_ms_during_requests":16.69,"idle_cpu_pct":0.01,"binary_mb":21.7}
{"framework":"gpui","startup_ms":179.93,"rss_mb_200_tabs":84.11,"load_50mb_ms":113.73,"rss_mb_50mb":197.64,"frame_p50_ms":16.67,"frame_p99_ms":16.78,"frame_max_ms":23.1,"frame_p99_ms_during_requests":16.78,"idle_cpu_pct":0.01,"binary_mb":21.7}
{"framework":"gpui","startup_ms":182.47,"rss_mb_200_tabs":85.36,"load_50mb_ms":114.5,"rss_mb_50mb":198.28,"frame_p50_ms":16.67,"frame_p99_ms":16.83,"frame_max_ms":33.35,"frame_p99_ms_during_requests":16.74,"idle_cpu_pct":0.01,"binary_mb":21.7}
```
**Median:** startup 182.47 ms, RSS 200 tabs 84.39 MB, load 50 MB 113.75 ms, RSS after 50 MB 197.64 MB,
frame p50 16.67 / p99 16.78 / max 23.1 ms, p99 during 20 concurrent requests 16.74 ms,
idle CPU 0.01 %, binary 21.7 MB.

**Clean release build:** 3m55s wall (801 s CPU) on a loaded machine. Binary 21.7 MB (stripped, thin LTO).

## How things were measured
- Frame time = interval between consecutive `Window::on_next_frame` callbacks. gpui runs these
  at the start of every frame it draws; each scripted step mutates state and calls `notify`, so
  each interval is one full layout/paint/present cycle, capped by vsync (16.67 ms at 60 Hz, so
  p50 = vsync means no missed frames). It is not a pure CPU/GPU cost figure.
- startup_ms: from `main()` entry to the callback at the start of the frame after the first one
  (first frame presented). Excludes pre-main process spawn.
- The 50 MB document is generated (untimed) as pretty JSON; `load_50mb_ms` covers the streaming
  re-indent pretty-printer + line index (blocking pool) + two frames (the frame showing it is presented).
- RSS = current resident size (mach `task_info`), after settling.
- Idle = getrusage CPU delta over 3 s after a 2 s settle.
- Bench disables gpui's default 30 fps caps for inactive windows / macOS Low Power Mode
  (`inactive_frame_interval`, `low_power_frame_interval = None`). This machine reports
  `powermode 1`; with defaults frames were pinned at 33.3 ms. Normal app runs keep the defaults.
- The 20 concurrent requests return 1 MB bodies after a 250 ms server delay; only ~20 frames fit in
  that window, so the "during requests" p99 rests on few samples.

## Notes
- **Toolchain:** the crates.io `gpui-kit` / `gpui-component 0.12` stack (gpui snapshot `gpui-pre 0.3.15`)
  does not compile on stable 1.93 (needs `cold_path`, `DropGuard`, `f32::consts::GOLDEN_RATIO`).
  I installed a side-by-side nightly (1.102) and pinned it in `rust-toolchain.toml`. Depending on a
  nightly compiler is a real cost for CI and packaging.
- **Ecosystem churn:** gpui-component is now published inside "GPUI Kit" (`gpui-kit` facade, `gpui-base`,
  republished Zed snapshots `gpui-pre-*`, optional `gpui-fast` fork). Docs are mostly the README plus
  source; I learned the API from crate source. Expect migration work on upgrades.
- **Hard parts:** (1) gpui-component's `Scrollbar` requested animation frames forever on the 2M-line list
  (about 34 renders per 3 s idle, 3-4 % CPU, 100-200 ms hitches; probably f32 precision on a ~38M px
  content height). The viewer uses a passive, non-draggable thumb instead; the sidebar keeps the library
  scrollbar. (2) The closure-heavy builder API and `cx.listener` / `cx.processor` take getting used to.
- **Virtualization:** `uniform_list` handles 2M rows trivially (about 40 lines laid out). Rows must be
  uniform height. No horizontal scroll in the viewer (lines clipped at 400 bytes) and no text selection
  (a Copy button copies the whole body).
- **Text editing:** gpui-component ships real `InputState` / `Editor` (code-editor mode, tree-sitter, LSP
  hooks, undo, selection, IME) and claims stable 200K-line editing. I used only the single-line input and
  did not stress the editor, so that claim is unverified here. It looks capable of backing a body editor.
- **Accessibility:** AccessKit is wired into the base components; not tested.
- **Windows/Linux:** the crates carry Windows and X11/Wayland platform code; I only ran macOS.
- **Idiomatic:** yes (entities, `Render`, `uniform_list`, `cx.spawn`). gpui has its own executor, so
  rigel-engine runs on a separate tokio runtime and results hop back to the UI.
