# 0012. Python scripting on RustPython

Status: accepted

## Context

Users want to write tests in Python (`lang = "python"` scripts and `*_test.py`
code-first files) with the same sandbox guarantees as the QuickJS engine.

## Decision

- `rigel-script` gains cargo feature `python` (default **off**, see size below; `rigel-cli --features python` turns it on) using `rustpython-vm`
  **0.6.0** (pure Rust; upgraded from 0.4.0 for RUSTSEC-2026-0394, which needed the MSRV bump to 1.95). Its `malachite` big-integer crates are LGPL-3.0-only and are allowed by narrow `deny.toml` exceptions; the owner decided to keep them and comply with the LGPL ([0043](0043-keep-python-and-comply-with-the-lgpl.md)).
- The interpreter is built without the RustPython standard library crate. The
  `pm` API is a Python prelude (`src/python/prelude.py`) over the same host
  operations as JS (`host_call`), so the runner is unchanged.
- No stdlib means no `os`/`socket`/`io` modules. RustPython still registers a few
  native modules (`posix`, `_io`, ...) unconditionally, so the prelude scrubs
  `sys.modules`, the std streams and `builtins.open`, hides the real `sys` behind
  a stub and replaces `__import__` (only `json`, `rigel`, `lib.*` resolve).
- Limits: wall-clock deadline and heap cap are enforced by a watcher thread that
  raises an exception in the script (RustPython checks signals per instruction);
  a script that swallows the exception is abandoned after a grace period. The
  heap cap uses a counting global allocator (per-thread counters, flag only).
- Recursion limit 200; interpreter runs on its own 48 MiB-stack thread.

## Binary size

Release `rigel` binary (LTO): 61,329,952 bytes without, 77,070,560 with Python:
**+15.7 MB**. That is over the 8 MB threshold for default-on, so the feature is
opt-in; release/desktop builds that want Python build with `--features python`.

## Consequences

- No `re`, `math`, `datetime`, `collections` (pure-Python stdlib is not bundled);
  `pm.expect(...).to.match` falls back to substring until a native `re` exists.
- Escape resistance is weaker than QuickJS (a large attack surface in a VM that
  was not built for untrusted code); the engine is covered by the same trust
  gate as JS (untrusted workspaces run no scripts). Class-hierarchy walks such as
  `object.__subclasses__()` panic inside RustPython; the panic is contained.
- A single huge allocation (`"a" * 10**10`) can exceed the cap before the watcher
  reacts; incremental growth is stopped.
- The heap counter makes `rigel-script` install a global allocator; binaries
  that want their own must disable the feature or wrap it.

## Update 2026-12-02: on by default

The user accepted the +15.7 MB size. The `python` feature is now on by default in `rigel-cli` and
`rigel-desktop`; build with `--no-default-features` for a lean binary without Python.
