# Spike: iced (0.14.0)

App: `apps/spike-iced/`. Run: `cd apps/spike-iced && cargo run --release` (add `--autosend` to auto-send the first request).
Bench: `cargo run --release -- --bench` (prints one JSON line, exits). Screenshot: `docs/spikes/iced.png`.

The demo collection is built in memory (no `examples/spike-collection` existed) and points at a small axum
server the app starts in-process (routes `/users`, `/echo`, `/large?mb=N`, `/slow`). `rigel_model::fs::load_collection`
is used automatically if `examples/spike-collection` exists. Sending goes through
`rigel_engine::http::{script_view, prepare}` and `HttpClient::send` inside `Task::perform`.

## Bench results (macOS, Apple Silicon, release, 60 Hz display)

```
{"framework":"iced","startup_ms":810.65,"rss_mb_200_tabs":97.17,"load_50mb_ms":250.34,"rss_mb_50mb":208.23,"frame_p50_ms":16.66,"frame_p99_ms":17.24,"frame_max_ms":19.34,"frame_p99_ms_during_requests":16.9,"idle_cpu_pct":7.93,"binary_mb":12.91}
{"framework":"iced","startup_ms":233.67,"rss_mb_200_tabs":96.78,"load_50mb_ms":260.71,"rss_mb_50mb":208.03,"frame_p50_ms":16.66,"frame_p99_ms":17.29,"frame_max_ms":36.41,"frame_p99_ms_during_requests":17.17,"idle_cpu_pct":0.37,"binary_mb":12.91}
{"framework":"iced","startup_ms":742.1,"rss_mb_200_tabs":93.67,"load_50mb_ms":249.88,"rss_mb_50mb":204.61,"frame_p50_ms":16.66,"frame_p99_ms":17.16,"frame_max_ms":19.07,"frame_p99_ms_during_requests":17.57,"idle_cpu_pct":0.34,"binary_mb":12.91}
```

Median (per metric):

```
{"framework":"iced","startup_ms":742.1,"rss_mb_200_tabs":96.78,"load_50mb_ms":250.34,"rss_mb_50mb":208.03,"frame_p50_ms":16.66,"frame_p99_ms":17.24,"frame_max_ms":19.34,"frame_p99_ms_during_requests":17.17,"idle_cpu_pct":0.37,"binary_mb":12.91}
```

Clean release build: 2m 02s (`cargo clean` then `cargo build --release`, thin LTO, codegen-units=1). Binary: 12.9 MB (stripped).

Notes on measurement:
- Frame time = interval between consecutive `RedrawRequested` events (`iced::window::frames()`), driven continuously
  during the scroll and request phases. It is vsync paced, so the floor is the refresh interval (16.67 ms);
  p99 near 17 ms means no frame missed vsync. It does not expose GPU present time.
- `startup_ms` = `main()` entry to the first `RedrawRequested` (excludes process exec/dyld). It varies a lot
  (230 ms to 810 ms) with GPU/font-db warmness.
- RSS is current resident size from `sysinfo` (not peak). `load_50mb_ms` = validate (serde `IgnoredAny`) +
  streaming re-indent + line index on a blocking thread, plus the frames until the document is on screen.
  Generating the 50 MB input is excluded.
- Idle = 3 s with the frame subscription removed (only a 500 ms timer); CPU from `getrusage`. Run 1's 7.9% looks
  like trailing work from the previous phase; runs 2 and 3 are about 0.35%.
- 20 concurrent requests hit an in-process server that sleeps 400 ms and returns 512 KB, while the viewer keeps scrolling.

## How it is built

- Elm architecture (`update`/`view`/`subscription`), `Task::perform` for HTTP and for pretty-print/index (off the UI thread), iced's `tokio` executor.
- Virtualized viewer written from scratch (iced has no virtual list): a line-start index (`Vec<u32>`) over the
  text, wheel/keyboard drive a line offset, and `responsive` renders only the visible lines as one
  `rich_text` (syntax-highlighted spans) plus one gutter `text`. A 50 MB body (about 2 M lines) costs an 8 MB index.
- Tabs are plain data; only the active tab is rendered. The tab strip is a horizontal `scrollable` (all 200 tab
  buttons are laid out each frame, fine at 200, would need virtualizing at thousands).
- Hand-styled buttons, inputs, pick_list and menus on a custom `Theme::custom` palette.
- Not done: draggable scrollbar thumb (indicator only), request editing beyond method/URL, text selection in the viewer.

## Honest assessment

- **Text editing / code editor:** the weakest area. `text_editor` exists in 0.14 but is a basic multi-line editor
  (one cosmic-text buffer for the whole document, no virtualization, minimal highlighter hook), so I did not use it
  for the 50 MB viewer. Read-only `rich_text` is not selectable/copyable. A real request-body editor with JSON highlighting,
  folding, find and multi-cursor would have to be built in-house on iced's low-level `advanced` widget API; there is no
  gpui-component-grade editor.
- **API stability:** iced is 0.x and breaks every release (application builder, `Task`, widget constructors, `operation`
  module paths). Docs are thin; the source and repo examples are the real documentation. Expect migration work per release.
- **Platforms:** wgpu renderer with tiny-skia software fallback; Windows, Linux (X11 and Wayland) and macOS are supported
  upstream. I only ran macOS. Accessibility: no AccessKit integration in 0.14, so screen readers will not see the UI.
- **Observed quirk:** a message that arrived before the first frame was drawn (boot-time autosend) updated state but
  did not trigger a redraw until the next event; delaying it fixed it. Likely a shell startup race.
- **What blocked me:** nothing major. Virtualization and the code view took custom work; it compiled in few iterations.
  The app is about 1,100 lines.
- **Idiomatic:** yes, plain Elm structure with Tasks and Subscriptions; the manual scroll offset for virtualization is the
  only non-idiomatic piece.
