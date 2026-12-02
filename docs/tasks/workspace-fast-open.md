# Task: blazing-fast app open (workspace index, session restore, response cache)

## Why
The #1 product goal is to never feel bloated. Opening Rigel with a large
workspace and many restored tabs must feel instant. Measured today:
`load_collection` on 10,000 requests (100 folders) takes **0.35–0.41 s warm
and 0.69 s cold**, because it reads and parses 10k small TOML files
sequentially before anything can show.

Budgets (from `ARCHITECTURE.md`), on a 10k-request workspace with 50 tabs:

| Operation | Budget |
|---|---|
| Workspace index load (warm) | < 20 ms |
| Restore session state (50 tabs) | < 10 ms |
| Open a restored tab (parse request + map cached response) | < 5 ms, any body size |
| Background re-validation of 10k files | < 150 ms |
| Full parallel parse of 10k files (no index) | < 100 ms warm |

## You own
- A new crate `crates/rigel-workspace/` (lib), including its tests and benches.
- The root `Cargo.toml` `[workspace.dependencies]` entries for any new deps you add (only add lines).

Do not edit other crates. Use `rigel-model` types and its public `fs`
functions. If you need a small public helper in `rigel-model`, **stop and
report** instead of adding it yourself.

Allowed new deps: `rayon`, `postcard` (or `bitcode`), `memmap2`, `blake3`,
`directories`, `serde`. Anything else needs a justification in your report.

## What to build

### 1. Parallel loader
`pub fn load_collection_parallel(root: &Path) -> Result<Collection, WorkspaceError>`
returns exactly what `rigel_model::fs::load_collection` returns (same items,
same order, same paths), but walks the directory once and parses request
files in parallel with `rayon`. Add a test that compares it with
`load_collection` on a generated tree.

### 2. Workspace index (sidebar data without parsing every file)
- `WorkspaceIndex` stores: collection name; the folder tree (name, seq, path);
  and for each request its path, name, method, url, seq, plus each file's
  `mtime_ns` and `len`. Serialize it compactly (postcard or bitcode) with a
  format version and a hash of the collection root path.
- `Index::open(root, cache_dir) -> (WorkspaceIndex, Freshness)`. It loads the
  cached index if one is present, otherwise builds it with the parallel
  loader. Freshness is `Cached` or `Built`.
- `index.revalidate(root) -> IndexDelta`. It stats every file in parallel,
  re-parses only the files that were added, changed or removed, and returns
  what changed (for the UI to apply) along with the updated index. It never
  re-parses unchanged files.
- Writes are atomic: write a temp file, fsync it, then rename. A corrupt or
  old-version cache must fall back to a rebuild and must never cause an error.
- Cache location: a caller-supplied `cache_dir`. Also provide a
  `default_cache_dir()` helper using `directories` (OS-appropriate app cache
  dir). Never write the cache inside the collection, because collections are
  committed to git.

### 3. Session state
- `SessionState { version, collections: Vec<PathBuf>, tabs: Vec<TabState>, active: Option<usize> }`.
  `TabState { request_path: Option<String>, collection: usize, draft: Option<Request>, scroll: (f32, f32), response: Option<ResponseRef> }`.
  A tab may be an unsaved scratch request (`request_path: None` with a draft).
- `save_session(path, &SessionState)` writes atomically. `load_session(path)`
  is tolerant: if the file is missing or corrupt it returns the default and
  never errors.
- Secrets: drafts are stored as-is in the user's private app data dir. Note
  this in the docs, because it's acceptable, unlike the collection files.

### 4. Response cache
- `ResponseCache::new(dir, max_bytes)` with
  `put(&ResponseMeta, body: &[u8]) -> ResponseRef` and
  `get(&ResponseRef) -> Option<CachedResponse>`.
- `CachedResponse` exposes the meta (status, headers, timing, size) and the
  body as a **memory map** (`memmap2::Mmap`). No copy of the body happens on
  open, so a 50 MB body opens in microseconds.
- Content-addressed with `blake3` (identical bodies are stored once). Evict
  least-recently-used entries past `max_bytes`. Atomic writes.

## Required tests & benches
- Correctness: parallel loader == sequential loader; index round trip;
  revalidate detects add, modify, delete and rename, and re-parses only what
  changed (count the parses); a corrupt cache falls back to a rebuild; session
  round trip and corrupt-file tolerance; response-cache dedupe, eviction and
  mmap contents.
- A benchmark (`#[ignore]` test or `benches/`) that generates a 10,000-request
  workspace in a temp dir (100 folders × 100 requests, realistic bodies and
  scripts like the files `rigel new` writes) and prints, in release mode, the
  times for every row of the budget table. Run it, and put the numbers in your
  report and in `crates/rigel-workspace/README.md`.

## Done when
The quality gates in `/CLAUDE.md` pass and the budgets are met, or you report
exactly which one isn't met and why.
