# Local patches to gpui-component 0.5.1

Vendored from crates.io (Apache-2.0) and wired in through `[patch.crates-io]` in the root
`Cargo.toml`. Drop this copy once upstream ships the fix.

1. `src/input/blink_cursor.rs`: `pause()` resumed blinking 300 ms later even when the input
   was not focused, so `InputState::set_value` on an unfocused input started an endless blink
   loop that repainted the whole window twice a second (about 1.4% idle CPU in Rigel).
   Blinking now resumes only between `start` (focus) and `stop` (blur).

2. `Cargo.toml`: depends on gpui without its default `windows-manifest` feature. Rigel's
   desktop binary embeds its own manifest (DPI, common controls, long paths); with gpui's as
   well the MSVC linker fails with `CVT1100: duplicate resource type:MANIFEST`.

3. `src/input/state.rs`: two read-only accessors. `InputState::text_bounds(range)` returns the
   window-space bounds of a byte range as last painted (it wraps the crate-private
   `range_to_bounds` the IME already uses), and `InputState::is_masked()` says whether the
   field hides its text. Rigel's `{{` variable autocomplete anchors its popup to the `{{`
   with the first and skips password fields with the second. Upstream's own completion
   menu was not used: it needs `lsp_types` (not re-exported), has no Tab accept, no flip
   above the caret, no custom rows (scope badge, masked preview), and does not apply to
   Rigel's own code editor.
