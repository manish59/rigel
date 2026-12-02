# rigel-workspace

Fast app open: parallel collection loader, binary workspace index, session
restore and a memory-mapped response cache.

| Piece | API |
|---|---|
| Parallel loader (identical to `load_collection`) | `load_collection_parallel`, `load_request` |
| Sidebar index + background revalidation | `WorkspaceIndex::open`, `.revalidate`, `.save`, `default_cache_dir` |
| Session (tabs, drafts, scroll) | `save_session`, `load_session` |
| Response cache (blake3, LRU, mmap) | `ResponseCache::{new, put, get}` |

## Design notes

- **Index cache**: `RGLX` + version + blake3 checksum + postcard payload, one
  file per collection root under the cache dir (never inside the collection).
  Any mismatch (magic, version, checksum, root hash, decode error) means
  "rebuild"; a bad cache is never an error.
- **Staleness**: a request file is unchanged iff `(mtime_ns, len)` match. The
  stat is taken before the read. `rigel.toml` and `folder.toml` are re-read on
  every scan. A same-length rewrite within one filesystem timestamp tick is
  not detected (as with git's index).
- **Unparseable files** are left out of the index and reported in
  `IndexDelta::errors`; they are retried on each revalidation.
- **Session**: drafts are stored as TOML text inside a postcard file (postcard
  cannot encode `Request`'s internally tagged enums). Drafts are stored as-is,
  secrets included, in the user's private app data directory. That is fine
  there, unlike in collection files; never point the session file at a
  collection.
- **Response cache**: `<body-hash>.body` + `<body-hash>.<meta-hash>.meta`;
  identical bodies are stored once; LRU by body mtime (refreshed on `get`).
  The entry just written is never evicted, so one oversized body is kept.
  The only `unsafe` is `Mmap::map`; files are replaced by atomic rename and
  never rewritten in place.

## Benchmark

```sh
cargo test -p rigel-workspace --release --test bench_fast_open -- --ignored --nocapture
```

10,000 requests in 100 folders (about 1.3 KB each, with bodies and scripts),
50 tabs (17 drafts, 3 with a 50 MB cached response), warm page cache, median
of several runs, Apple silicon laptop (10 cores), quiet machine:

| Operation | Budget | Measured |
|---|---|---|
| Sequential `load_collection` (reference) | n/a | ~425 ms |
| Full parallel parse, no index | < 100 ms | ~140-165 ms (missed) |
| Index build from scratch (parallel scan) | n/a | ~150 ms |
| Workspace index load (warm) | < 20 ms | ~2.3 ms |
| Background re-validation of 10k files | < 150 ms | ~23 ms |
| Restore session state (50 tabs) | < 10 ms | ~0.3 ms |
| Open restored tab (parse + map 50 MB response) | < 5 ms | ~0.1 ms |
| App open: index + session + active tab | < 150 ms | ~3 ms |

The parallel full parse misses its budget on macOS. Parsing 10k files takes
about 25 ms across cores; the rest is `open()`, which costs about 17 us per
file here, and throughput stops scaling past about 6 threads (the kernel
serializes it). The index exists so that this path is only taken on a cold
start with no cache.
