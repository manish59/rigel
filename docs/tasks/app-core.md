# Task group: `rigel-app-core`, the framework-independent brain of the desktop app

The desktop GUI framework (gpui, iced or Tauri) is being chosen by benchmark.
Everything the app *does*, as opposed to how it draws, lives in this crate,
so the GUI layer stays thin and every behaviour has unit tests. **No GUI
dependencies are allowed in this crate.**

Product rules:
- Rigel has Postman's capabilities with its own design, and must be better
  than Postman.
- It must be fast: every operation below has to stay smooth on a 50 MB body
  (~2M lines).
- Keep work proportional to the change or the visible area, never to the
  document size, except for explicit whole-document actions (Beautify, Replace all).

The crate is `crates/rigel-app-core` (lib). Two agents build it in parallel,
in separate modules. Each agent owns only its listed files, plus add-only lines
in `crates/rigel-app-core/Cargo.toml` and the root `[workspace.dependencies]`.
The lead created the crate skeleton (`src/lib.rs` declares both modules); do
not edit `lib.rs` except to add `pub mod` lines inside your own module tree.

Allowed dependencies: `ropey`, `regex`, `serde`, `serde_json` (preserve_order),
`quick-xml`, `unicode-segmentation`, `memchr`, `rigel-model`, `rigel-engine`
(for interpolation), `rigel-script` (VariableScopes), `url`.

## A. `editor` module: `src/editor/**`
The text-editing engine used by the body, script, pre-request and docs
editors, and (read-only) by the response viewer.
1. **Buffer:** a rope (`ropey`) with byte/char/line conversions; a line index
   that builds in O(n) once and updates incrementally per edit; multiple
   selections (multi-cursor); grapheme-aware movement (word, line, doc
   start/end, page).
2. **Undo/redo:** grouped transactions (typing coalesces within 500 ms,
   paste is a single step, replace-all is a single step); selection restored
   on undo.
3. **Find / replace:**
   - Match case, whole word, regex (with capture groups `$1` in
     replacements), and in-selection.
   - Find next/prev wraps around.
   - Report the match count, computing it incrementally for huge documents:
     return the first N matches quickly, then keep counting in chunks through
     a resumable `FindCursor`.
   - Replace-all on 50 MB must take < 1 s and be one undo step.
   - Invalid regex returns an error, not a panic.
4. **Beautify / minify:**
   - JSON, preserving key order and number text exactly (no float round-trip).
   - JSON with `{{var}}` placeholders where values go (`{"id": {{id}}}`)
     must survive beautify unchanged apart from whitespace.
   - XML/HTML via `quick-xml`.
   - GraphQL (a simple indentation-based formatter).
   - The configured indent is 2 or 4 spaces, or tabs.
   - If the input is invalid, return a positioned error (line, column) and
     leave the text untouched.
5. **Syntax highlighting:** an incremental tokenizer for JSON, XML/HTML,
   JavaScript (enough for scripts: keywords, strings, template literals,
   comments, numbers, regex literals as best effort) and GraphQL. Tokens
   come per line with resumable state, so only visible lines plus a dirty
   range are re-tokenized. Classes: key, string, number, bool/null, keyword,
   comment, punctuation, variable (`{{…}}`), error.
6. **Folding:** fold ranges for JSON, XML and JS brackets.
   `fold_ranges(visible_range)` is cheap; collapsed state maps visible rows
   to buffer lines.
7. **JSON path:** the JSONPath of the value at the cursor (for "copy path"),
   and JSONPath filtering of a response (`$.items[*].id`) that returns a new
   read-only document.
8. **Benchmarks** (an `#[ignore]` test, release mode), reported in your report
   and in `crates/rigel-app-core/README.md`:
   - Build the line index on 50 MB: < 150 ms.
   - Insert a char in the middle of 50 MB: < 1 ms.
   - Find the first 1,000 matches: < 20 ms.
   - Replace-all 100k matches: < 1 s.
   - Beautify 50 MB minified JSON: < 1.5 s.
   - Tokenize the visible 60 lines: < 1 ms.

## B. `state` module: `src/state/**`
The app's view-model: what the GUI renders and the commands it dispatches.
1. **Workspace and tabs:**
   - Open, focus, close, close others/right, pin, duplicate, reorder, and
     reopen the last closed tab.
   - Dirty tracking against the saved request.
   - Unsaved scratch tabs.
   - At most N live editors, with the rest kept as cheap snapshots.
   - Serializable into a `rigel-workspace` session. The crate may not be
     merged yet; define your own `TabSnapshot` serde type and keep it simple.
2. **Request draft editing:**
   - **URL and params:** two-way sync between the URL query and the params
     table, preserving wire encoding per the model contract (`Request.params`
     are stored wire-encoded), disabled rows, duplicate keys and order.
     Editing either side never scrambles the other, including path variables
     (`/users/:id` → a path-variables table).
   - **Headers:** auto-generated headers are computed as a read-only preview
     of what the engine will send (Content-Type from body mode, Content-Length,
     Authorization from auth with the secret masked, User-Agent, Accept,
     Host, cookies). Each can be overridden or disabled, like Postman's hidden
     headers but explicit. Reuse `rigel-engine` prepare logic where possible,
     without sending anything.
   - **Body mode switching** keeps each mode's content, so switching raw →
     form → raw loses nothing. The raw language (JSON/XML/Text/HTML/JS)
     drives highlighting and Content-Type.
   - **Bulk edit:** key-value tables ↔ `key: value` text, round-tripping
     disabled rows as `// key: value`.
3. **Variables:**
   - Find `{{var}}` spans in any field.
   - Resolve each span to value plus scope (local / data / environment /
     collection / global / dynamic `$…`), using the same precedence as the
     engine.
   - Flag unresolved spans.
   - Secrets resolve to a masked value.
   - Autocomplete returns candidates for a prefix.
4. **Commands and shortcuts:**
   - A command registry: id, title, default keybinding per OS, and a
     "when" context.
   - A command palette with fuzzy search, scored and ranked.
   - User keybinding overrides with conflict detection.
   - Include every command the GUI needs, for example: send, save, save as,
     new tab, close tab, reopen tab, next/prev tab, find, replace, beautify,
     zoom in/out/reset, UI scale, toggle sidebar, focus URL, switch
     environment, duplicate request, copy as cURL, open console, settings.
5. **Zoom and settings:**
   - Editor font zoom in steps (50–300%) and UI scale (75–200%), kept
     separately.
   - Font family and size, indent, theme (light/dark/system plus a
     high-contrast option), and proxy/TLS/timeout defaults.
   - The settings model serializes to TOML; unknown keys are preserved
     (forward compatibility).
6. **History:** an append-only, bounded in-memory history model (request,
   response meta, time, source: user, runner, or agent with its name),
   searchable by URL, method, status or text. Persistence comes later.

## Tests
Unit tests for every numbered item. Property-style tests where cheap, e.g.
URL ↔ params sync round-trips; applying an edit then undoing restores the text.

## Done when
The quality gates in `/CLAUDE.md` pass. Report the API surface (short),
benchmark numbers (agent A) and any judgment calls.
