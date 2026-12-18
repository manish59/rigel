# 0046: Pure-computation standard modules in the Python sandbox

- Status: proposed
- Date: 2026-12-16
- Builds on: 0012, 0043

## Context

Python scripts run in RustPython with an import allowlist
(`crates/rigel-script/src/python/prelude.py`, `_ALLOWED = ("json", "rigel", "sys", "builtins")`)
plus the project's own `scripts/lib/*.py`. `open`, `input` and `exit` are removed, and the import
machinery is sealed (RIGEL-AUDIT-051). That is right: a cloned project's scripts must not
reach the machine.

But the allowlist also leaves out modules that **only compute**, which ordinary tests need:

| Need | Module |
|---|---|
| Verify a webhook's HMAC signature, check a checksum, hash an id | `hashlib`, `hmac` |
| Decode a JWT or a base64 payload | `base64` |
| Match ids, versions, log lines | `re` |
| Token expiry, "within the last 28 days", time zones | `datetime` |
| Parse a CSV or TSV response body | `csv` (over text), `io.StringIO` |
| Compare expected and actual text in a failure message | `difflib` |
| Build and parse URLs and query strings | `urllib.parse` |
| Exact money arithmetic, statistics on response times | `decimal`, `statistics`, `math` |

JavaScript scripts already have the equivalents (`crypto-js`, `moment`, `csv-parse`), so a
Python user gets less than a JavaScript user. Users also cannot see the limit in advance. An
agent writing tests over MCP learns it only by running a script and reading the `ImportError`.

## Decision

1. **Allow a fixed list of pure-computation modules:**
   - text: `re`, `string`, `textwrap`, `difflib`, `unicodedata`;
   - hashing and encoding: `hashlib`, `hmac`, `base64`, `binascii`;
   - dates and numbers: `datetime`, `math`, `statistics`, `decimal`, `fractions`;
   - data structures: `itertools`, `functools`, `collections`, `operator`;
   - formats: `csv`, `urllib.parse`;
   - `io`, with only `StringIO` and `BytesIO` exposed.
2. **Never allowed:** anything that reaches the OS, the network, threads or code loading.
   That includes `os`, `sys` beyond its current stub, `subprocess`, `socket`, `threading`,
   `ctypes`, `importlib`, `pickle`, `marshal`, `shutil`, `pathlib`, `glob`, `tempfile`, file
   `io`, `time.sleep` and `random` (use `rigel.faker`, which is seeded per run).
3. **Each module is audited before it is added**, like RIGEL-AUDIT-051:
   - Its globals and the objects it returns must not lead to a loader, a native module or the
     OS (for example, `re`'s compiled patterns, or `datetime` importing `time`).
   - Modules are pre-imported at startup, before the import machinery is closed, and handed
     out as fixed objects, as `json` is today.
   - Every module gets an escape test in the sandbox suite.
4. **Make the limit visible:**
   - The `ImportError` lists the allowed modules.
   - `rigel://docs/file-format` and `validation_guide` list them.
   - `rigel validate` reports a disallowed `import` or a call to `open()` statically, with the
     file and line, before anything runs.

## Agent support (MCP)

- An agent reads the allowed list from the guide instead of discovering it with throwaway runs.
- `validate` (also through MCP) catches a disallowed import as a normal problem with a fix hint
  ("use `rigel.faker` instead of `random`", "file access is not available to scripts").

## Consequences

- The modules come from RustPython's standard library (native modules and frozen pure-Python
  files). The binary grows slightly; measure it.
- Each new module is a security review item. The list grows only through this record or a
  successor.
- Behaviour differs from CPython where RustPython does. The docs say so and link to RustPython's
  compatibility notes.
