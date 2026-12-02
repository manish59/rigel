# Task: cURL command importer

## You own
- `crates/rigel-import/src/curl.rs` (you may split into `src/curl/` submodules)
- `crates/rigel-import/tests/curl.rs`

Do not edit any other file. Allowed dependency (already present): `shell-words`.

## Contract

`CurlImporter` implements `rigel_import::Importer` (see `src/lib.rs`).
`detect` is already written — keep it (you may extend it to accept a leading
`$ ` prompt). Implement `import`. Build from
`rigel_import::empty_collection("Imported from cURL")`; one `Item::Request`
per curl command. Unknown flags → warning (`"ignored option --foo"`), never
an error. Input with no curl command → `ImportError::Invalid { format: "curl", .. }`.

## Input handling
- Multiple commands: each starts with `curl` at the beginning of a line
  (after joining continuations). Blank lines separate nothing special.
- Line continuations: bash `\` + newline, Windows cmd `^` + newline,
  PowerShell `` ` `` + newline.
- Quoting: single, double, and bash ANSI-C `$'…'` (Chrome's "Copy as cURL
  (bash)" emits it: handle `\n`, `\t`, `\\`, `\'`, `\"`, `\xHH`, `\uHHHH`).
  `shell-words` does not support `$'…'` — pre-process it.
- Short flags may be attached (`-XPOST`, `-HAccept:x`) or combined where
  curl allows (`-sSL`, `-kL`).

## Flag mapping

| curl | Rigel |
|---|---|
| URL argument or `--url` | `url` (query string split into `params`, values percent-decoded; keep `{{vars}}`); scheme-less URL kept as-is |
| `-X/--request` | `method` |
| `-H/--header "K: V"` | `headers` (`K;` form = empty value). `Content-Type` is kept as a header |
| `-d/--data/--data-raw/--data-ascii/--data-binary` (repeatable, joined with `&`; `@file` → warning, `Body::Binary { path }` for `--data-binary @file`) | body (see below); implies `POST` unless `-X`/`-G` |
| `--data-urlencode` (`name=value`, `=value`, `value`) | urlencoded field(s) |
| `--json <data>` | `Body::Json`, plus `Content-Type: application/json` and `Accept: application/json` headers unless set |
| `-F/--form k=v`, `k=@path`, `k=<path` (`;type=…` → warning) | `Body::Multipart` |
| `-u/--user user:pass` | `Auth::Basic` (no colon → empty password) |
| `-G/--get` | move data into query `params`, method `GET` |
| `-I/--head` | `HEAD` |
| `-A/--user-agent` | `User-Agent` header |
| `-e/--referer` | `Referer` header |
| `-b/--cookie "a=b; c=d"` | `Cookie` header (a value without `=` is a cookie file → warning) |
| `-k/--insecure` | `settings.verify_tls = false` |
| `-m/--max-time <secs>` (may be fractional) | `settings.timeout_ms` |
| `-L`, `--compressed`, `-s`, `-S`, `-v`, `-i`, `--http1.1`, `--http2`, `-o`, `-O` | ignored silently |

### Body selection for `-d` data
- `Content-Type` header contains `json`, or the data parses as a JSON object/array → `Body::Json`.
- Otherwise, if every `&`-separated part has the form `k=v` → `Body::FormUrlencoded` (percent-decode keys and values).
- Otherwise `Body::Raw { content_type: None }`.

Request `name`: `"<METHOD> <path>"` (e.g. `GET /v1/users`), `/` for an empty path.

## Required tests
1. Chrome "Copy as cURL (bash)" sample with `$'…'` body, `-H` lines,
   `--compressed`, `-b` → method POST, JSON body, cookie header.
2. Firefox/"Copy as cURL (cmd)" style with `^` continuations.
3. Each row of the flag table, including combined/attached short flags.
4. `-G` with `-d` → query params; `--data-urlencode` variants.
5. Two commands in one input → two requests, in order.
6. Unknown flag → warning, request still imported.
7. Garbage input → `Invalid`.
8. `rigel_import::import(text, None)` auto-detects curl.

## Done when
Quality gates in `/CLAUDE.md` pass. Report: what you built, test count, any
spec ambiguities or contract problems.
