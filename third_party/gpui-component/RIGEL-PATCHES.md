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

4. `src/input/input.rs`: `PROBE`, an optional extra child for every input keyed
   `input-<entity id>`. Rigel's desktop QA driver (`--qa`, `apps/rigel-desktop/src/qa/`) sets
   it to an invisible element that records where the field was laid out, so a QA step can
   click and type into the field the way a user does. Unset (and free) in normal runs.

5. `src/layer.rs` (new) and every `deferred(` in `popover.rs`, `select.rs`, `color_picker.rs`,
   `date_picker.rs`, `menu/context_menu.rs`, `menu/app_menu_bar.rs` and `input/popovers/*`:
   a nesting-safe `deferred`. gpui panics with "cannot call defer_draw during deferred
   drawing" when a deferred element (a dropdown, context menu, popover) is drawn inside
   another deferred overlay (GitHub issue #13: Rigel crashed). `layer::deferred` defers at the
   top level; inside a deferred layer it queues its child on the enclosing layer, which lays it out
   and paints it after its own content (on top, and it takes the mouse). Rigel's own overlays use
   it too (`gpui_component::layer::deferred`).

6. `src/input/element.rs`: `layout_lines` shaped every line of an empty input's placeholder
   with the runs for the whole placeholder. With a placeholder of more than one line the run
   was longer than the line, and gpui's text system sliced past the end of the line and
   panicked (Rigel crashed on macOS, 2026-12-10). `placeholder_lines` now gives each line
   only the runs over its own bytes (test `test_placeholder_lines_give_each_line_only_its_runs`).

7. `src/highlighter/highlighter.rs`, `src/highlighter/diagnostics.rs`: dropped `usize` from
   the `use std::{...}` lists. It imported the deprecated `std::usize` module, so every
   `usize::MAX` there warned "use of deprecated constant" when building Rigel.
