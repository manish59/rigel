# Local patches to gpui-component 0.5.1

Vendored from crates.io (Apache-2.0) and wired in through `[patch.crates-io]` in the root
`Cargo.toml`. Drop this copy once upstream ships the fix.

1. `src/input/blink_cursor.rs`: `pause()` resumed blinking 300 ms later even when the input
   was not focused, so `InputState::set_value` on an unfocused input started an endless blink
   loop that repainted the whole window twice a second (about 1.4% idle CPU in Rigel).
   Blinking now resumes only between `start` (focus) and `stop` (blur).
