# 0001. Desktop UI toolkit: gpui, not Tauri or iced

- **Status:** accepted (2026-12-02)
- **Sources:** `docs/spikes/{gpui,iced,tauri}.md`, `docs/tasks/gui-spike.md`,
  `ARCHITECTURE.md` ("Decision: desktop UI framework = gpui"), `docs/desktop.md`

## Context

Speed is the product's first goal. The `ARCHITECTURE.md` performance budgets include a cold
start under 300 ms, 100 tabs under 250 MB, and a 50 MB JSON response opening in under 1 s.
Electron and webview clients are what Rigel means to replace. Three candidates were built as
the same prototype: sidebar, tabs, request bar, a virtualized 50 MB JSON viewer, and Send
through `rigel-engine`. Each was measured with the same scripted benchmark on macOS arm64,
release builds:

| | gpui | iced 0.14 | Tauri 2 (WKWebView) |
|---|---|---|---|
| Startup (median) | 182 ms | 742 ms | 1,623 ms |
| RSS, 200 tabs | 84 MB | 97 MB | 212 MB (process tree) |
| Load 50 MB JSON | 114 ms | 250 ms | 1,132 ms |
| Frame p99 while scrolling | 16.8 ms | 17.2 ms | 45 ms |
| Idle CPU | 0.01 % | 0.4 % | 1.1 % |
| Stripped binary | 21.7 MB | 12.9 MB | not comparable (uses the system webview) |

gpui also had the strongest text-editing story (gpui-component: tree-sitter highlighting,
undo, IME). Its drawbacks: it is pre-1.0, its API changes with Zed's needs, the docs are thin,
and the newest `gpui-component` needed a nightly compiler.

## Decision

Use **gpui** for `apps/rigel-desktop`, pinned to a pair that builds on stable Rust:
`gpui = "=0.2.2"` (feature `runtime_shaders`) and `gpui-component = "=0.5.1"`. Keep behaviour
out of the view layer, in `crates/rigel-app-core` (editor engine and view-model), so the UI
stays thin and replaceable.

## Consequences

- No nightly toolchain, but the app is frozen on an October 2025 gpui snapshot. An upgrade
  means bumping both pins together and fixing API drift.
- The exact pin also freezes transitive crates: `taffy 0.9.0` requires `grid ^0.18`. `grid`
  has an open advisory (GHSA-38c5-483c-4qqp, fixed in `grid 1.0.1`) that Dependabot cannot
  apply. See `docs/PROJECT_AUDIT.md`.
- gpui brings its own HTTP stack (`zed-reqwest` with rustls and `ring`), which adds a second
  TLS crypto provider to the desktop binary (see [0008](0008-aws-lc-rs-tls-provider.md)).
- Desktop views are hard to test headlessly. Logic must be unit-tested in plain structs or in
  `rigel-app-core` (see `docs/TESTING_STRATEGY.md`).
- Linux builds need X11, Wayland and Vulkan development libraries (README).
- The shipped app regressed against the spike: idle CPU 1.2 %, RSS +22 %, a first cold start
  of 263 ms (`docs/handoffs/CURRENT_SESSION_HANDOFF.md`). The budgets must be re-measured.
