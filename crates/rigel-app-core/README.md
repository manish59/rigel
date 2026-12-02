# rigel-app-core

Framework-independent brain of the Rigel desktop app. No GUI dependencies.

## Editor (`editor` module)

Text-editing engine for the body, script, pre-request and docs editors and the
read-only response viewer. Designed for 50 MB documents: nothing does
whole-document work per keystroke or per frame.

| Piece | What it is |
|---|---|
| `Buffer` | `ropey` rope (LF / CRLF lines only). Char-offset API with byte/char/line conversions, grapheme/word motion. The line index is the rope's per-node line counts: built in the same O(n) pass as the rope, updated in O(log n) per edit. Cloning is O(1). |
| `Selections` | Sorted, merged multi-cursor selections with goal column. |
| `Document` | Buffer + selections + undo + change log. Typing coalesces within 500 ms (cursor moves break it), paste/newline/replace-all/beautify are single steps. Selections are restored on undo/redo. Whole-document actions store an O(1) rope snapshot, not a copy. |
| `FindQuery` / `FindCursor` | Match case, whole word, regex (`$1` captures), in-selection (scope frozen at query creation), wrap-around next/prev. Scans in 256 KiB windows with 64 B left context; `first_matches(n)` returns early, `FindCursor::advance` keeps counting in chunks and reports `Stale` if the buffer changed. Invalid regex returns `FindError`. |
| `format` | `beautify` / `minify` for JSON (streaming, key order and number text byte-exact, `{{var}}` placeholders pass through), XML/HTML (`quick-xml`, void tags and raw `<script>`/`<style>` in HTML mode), GraphQL. Indent 2/4/tab. Errors carry 1-based line/column and leave the document untouched. |
| `Highlighter` | Per-line tokenizers (JSON, XML/HTML, JavaScript, GraphQL) with resumable `u32` state. Only requested lines are lexed; edits truncate cached state at the changed line. JSON is stateless so jumping anywhere is O(1). Lines over 20,000 bytes are tokenized only up to that prefix. |
| `FoldIndex` / `FoldState` | Fold ranges for JSON/JS brackets and XML/HTML tags. Built once (resumable `FoldBuilder` for background use), shifted per edit, flagged stale when an edit touched structural characters. `fold_ranges(visible)` is a binary search; `FoldState` maps visible rows to buffer lines. |
| `jsonpath` | `path_at` (JSONPath of the value at the cursor, for "copy path") and `filter` / `filter_document` (`$.items[*].id`, slices, unions, `..`, filters with `== != < <= > >= =~ && \|\| !`) returning a read-only document whose values keep their exact source text. |

### Benchmarks

`cargo test --release -p rigel-app-core --test editor_bench -- --ignored --nocapture`

Document: 52.4 MB of pretty-printed JSON, 1.01M lines. Apple Silicon, release
profile (thin LTO). Medians where noted; all budgets met.

| Operation | Budget | Measured |
|---|---|---|
| Build buffer + line index (best of 3) | < 150 ms | 16 ms |
| Insert one char mid-document (median of 200, with undo bookkeeping) | < 1 ms | 0.001 ms (worst 0.08 ms) |
| Find first 1,000 matches | < 20 ms | 0.2 ms |
| Replace-all, 101,019 matches (one undo step) | < 1 s | 28 ms |
| Beautify 50 MB minified JSON (end to end through `Document`) | < 1.5 s | 184 ms |
| Tokenize visible 60 lines (JSON, median) | < 1 ms | 0.03 ms |

Informational (not budgeted):

| Operation | Measured |
|---|---|
| Count 1.01M matches via chunked `FindCursor` | 21 ms |
| Sparse case-insensitive regex find-next | 4.9 ms |
| JS tokenize 60 lines after a cold jump to the middle (prefix scan of 505k lines) | 181 ms; 0.05 ms once warm |
| Fold index build (whole document, one pass) | 303 ms; `fold_ranges(60 lines)` 0.0002 ms |
| `path_at` at the middle of the document | 69 ms |
| JSONPath filter over 50 MB | 373 ms |
| Minify 50 MB back | 180 ms |

Notes: stateful languages (JS, XML, GraphQL) must scan from the last cached
line to reach a distant line the first time; JSON does not. The fold index and
`path_at` are O(n) actions meant for idle/background or explicit user actions.
