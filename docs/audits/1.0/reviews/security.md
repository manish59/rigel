# 1.0 audit: security review (excluding MCP)

- Commit: `326ba79c` (`main`), reviewed 2026-12-14.
- Reviewer: independent read-only security reviewer (AI agent).
- Status vocabulary: **Verified** means the code path was traced end to end or reproduced. **Suspected** means it is plausible from the code but was not exercised.

## Scope covered

I read the `SECURITY.md` threat model and checked it against the code for these areas:

- QuickJS sandbox (`crates/rigel-script/src/js.rs`) and RustPython sandbox (`crates/rigel-script/src/python/`, `prelude.py`).
- Script library `require` and `import lib.x` (`crates/rigel-engine/src/script_lib.rs`).
- Workspace trust across the CLI, the desktop app, the engine and `rigel-workspace`.
- Importers: OpenAPI `$ref` bundling, docker-compose `env_file`, Bruno, Postman bulk, and file-name slugging.
- Secrets: the vault (AES-GCM, nonce, AAD, 0600 atomic writes), DPAPI, the masking of run reports, and the `rigel-diag` scrubber.
- TLS-bypass knobs.
- The read-only SQL classifier in `rigel-db`, and how it interacts with the per-driver read-only sessions.
- The capture HTTP server and the mock server (bind address and `body_file` traversal).
- Argument handling in `rigel-vcs`.
- The `rigel-plugin` wasmtime host.
- The `rigel-update` signature, hash and downgrade checks.
- `rigel-server`: authentication, SQL string building, OIDC email linking, and a heuristic sweep of handler authorization.
- Every `unsafe` site.
- `scripts/install.sh` and `install.ps1`.
- `cargo deny check advisories`.

## Method

- I read the code with `rg`, `sed` and `git`. I did not run `cargo build` or `cargo test`.
- I ran `cargo deny check advisories`. Result: `advisories ok`, with the ignores listed in `deny.toml`.
- To reproduce the Python sandbox findings I used the already-installed binary `~/.local/bin/rigel` (it reports `rigel 0.9.0-beta.3`, the same version as the workspace). I ran it on throw-away test files in a scratch directory outside the repo, using `rigel test <dir> --trust`.
- I did not change any repository file except this report.

## Sound (checked, no defect found)

- **QuickJS sandbox.**
  - Natives are limited to `__rigel_host`, `__rigel_lib` and `__rigel_random`. `require` resolves only the bundled `LIBS` list.
  - The memory limit (`set_memory_limit`) and the interrupt-handler deadline apply per run.
  - Explicit waits are capped at 300 s in total.
  - `max_sends` is enforced in `host_call`.
  - A pooled runtime is thrown away after any limit or engine error, or when jobs are still pending (`js.rs:224-250`). I found no state leaking from one script to the next.
  - Both `unsafe Module::load` calls load only bytecode that `Module::write` produced in the same process, from constant sources.
- **Script library.** `script_lib::read` refuses non-`Normal` path components, canonicalizes paths, checks `starts_with(root)`, allows only `.js`/`.py`, and caps files at 1 MiB. Symlinks are covered by a test.
- **Python sandbox, file and process access.** The binary I tested has no `posix` module and no `FileIO`. `BuiltinImporter.find_spec('posix')` returned `None`, and `_io.open` raised `UnsupportedOperation`. I found no file, process or socket access (but see security-02).
- **Trust gating, main paths.**
  - These commands call `cmd_trust::decide`: `rigel run` (`main.rs:899`), `send`, `load`, `mock`, `db`, `protocol`, `assure`/`prove`, and `test` (the code-first tests refuse to run untrusted).
  - In restricted mode the engine (`single.rs:877-900`) drops request-level proxy and TLS settings, refuses file bodies and skips scripts.
  - `[hosts]` aliases are ignored in restricted mode (`single.rs:56`). External secret references are refused (`secret_refs.rs:46`).
  - In the desktop app, `start_prove` checks `ws.trust.level()` before it uses `Trust::Full` (`assure_ui.rs:349`). The protocol dialog checks `ctx.trusted` (`protocol_ui.rs:306`).
- **Importers.**
  - OpenAPI external `$ref`s stay inside a canonical root, with at most 256 files, 8 MiB per file and 32 MiB in total. Only regular files are read (`openapi.rs:146-175`).
  - Compose `env_file` and `.env` files are read only inside the compose folder (`compose/mod.rs:373-461`). `include:` and `extends` are not followed.
  - Bruno uses `symlink_metadata`. Output file names go through `slugify`, which emits only `[a-z0-9-]` and handles Windows device names (`rigel-model/src/fs.rs:607`).
- **Vault.**
  - AES-256-GCM with a random 96-bit nonce from `aws_lc_rs::rand` for each seal.
  - The AAD binds the version and the scope (`vault/mod.rs:676-700`).
  - Files are written `create_new` with mode 0600 through temp file, fsync and rename. The directory is set to 0700.
  - DPAPI `unsafe` use is correct: the input lives for the whole call, the output is copied and then freed with `LocalFree`.
- **Report masking.** Before any reporter writes, `rigel run` masks the summary with the run's secrets, the known secrets and the resolver's values (`main.rs:1136-1145`). The JUnit, Markdown and HTML writers read that masked summary.
- **Redirects.** `same_origin` compares scheme, host and port (`http.rs:1645`). Credential-like headers are dropped across origins (`http.rs:1653`).
- **Mock server.** It binds `127.0.0.1` by default (`cmd_mock.rs:40`). `body_file` is canonicalized and must be within the collection root (`rigel-mock/src/lib.rs:357`, `portable::is_within`).
- **Capture HTTP server.** It only takes input: there is no read API on the capture port. A non-loopback bind is refused without `allow_remote` (`rigel-capture/src/lib.rs:104`). Bodies are size-capped.
- **rigel-vcs.**
  - Every user-supplied ref goes through `validate_ref`/`validate_rev`, which refuse a leading `-`.
  - `clone` puts `--` before the URL. Path arguments come after `--`.
  - `protocol.ext.allow=never` and `core.fsmonitor=false` are set on every command, and `core.hooksPath=/dev/null` on read-only commands (`git.rs:142-167`).
- **Plugins (`rigel-plugin`).**
  - Fuel, epoch wall-clock limits and `StoreLimits` (256 MiB memory, 8 instances, tables and memories) apply.
  - WASI has no sockets, no inherited stdio and no preopens unless a directory is granted.
  - HTTP is limited to http/https with no redirects, uses a host allow-list from the user's grants (`grants.toml`, outside collections) and caps the body size.
  - Secrets are only those granted. Installing from a URL requires a SHA-256.
- **Auto-update (ADR 0018).**
  - The manifest is checked with Ed25519 `verify_strict` against the compiled-in `RELEASE_KEYS` (one key present, `keys.rs:17`). The debug-only environment key is under `cfg(debug_assertions)`.
  - Manifest and signature sizes are capped. The asset URL must be https, or http only to loopback.
  - Downgrades are refused unless the organization pins a version. The size and SHA-256 are checked before extraction (`download.rs:72`).
- **rigel-server.**
  - Every `AssertSqlSafe(format!(…))` site interpolates only constant column lists or fixed clauses chosen from a whitelist (`scim.rs:600-631`, `audit/mod.rs`, `jobs/api.rs`). I found no SQL injection.
  - Bearer tokens are stored only as SHA-256 hashes, and expiry and the disabled flag are checked.
  - Session CSRF uses a constant-time token check plus an Origin check (`auth.rs:164-249`).
  - OIDC never links an existing account by email (`oidc.rs:939-1000`).
  - All 126 handlers that take `AuthCtx` reference an authorization or ownership check (heuristic sweep only; see Not covered).
- **TLS bypass knobs.** Each is either an explicit CLI flag (`--insecure` on `check` and the queue commands), a request setting that restricted mode removes, or `allow_insecure_idp` on the server, which defaults to `false` outside `for_tests`.
- **Dependencies.** `cargo deny check advisories` passes. I spot-checked the `rumqttc` ignore: its `src/tls.rs` uses `webpki::Error` only as an error type.

## `unsafe` inventory

My count is 70 real `unsafe` code sites plus 13 non-code text matches: CSP `'unsafe-inline'` strings, "unsafe path" error messages and policy test names. The brief says 71; the difference is in how the sites are grouped and counted. No workspace `unsafe_code` lint is set, so the `#[allow(unsafe_code)]` attributes have no effect.

| Site | Count | Judgment |
|---|---|---|
| `crates/rigel-script/src/js.rs:364,564` `Module::load` | 2 | Sound: bytecode comes from `Module::write` in the same process, from constant sources. |
| `crates/rigel-script/src/python/alloc.rs:34-64` (`GlobalAlloc` and flag deref) | 10 | Sound: it delegates to `System`. The flag pointer is cleared by `Guard::drop` before its `Arc` drops. The cap it enforces is advisory, not hard (security-02). |
| `crates/rigel-secrets/src/vault/dpapi.rs:55,80,88,90` | 4 | Sound: lifetimes are correct, and `LocalFree` runs after the copy. |
| `crates/rigel-cli/src/cmd_secrets.rs:455,473` (Windows console mode) | 2 | Sound. |
| `crates/rigel-cli/src/cmd_services.rs:317` (`SetHandleInformation`) | 1 | Sound. |
| `crates/rigel-db/src/sqlite.rs:157` `sqlite3_interrupt` | 1 | Sound: the handle is cleared under the same lock before close, and the call is documented as thread-safe. |
| `crates/rigel-stream/src/kafka.rs:802,816` OAuth token set and `CStr` read | 2 | Sound: the buffers are NUL-terminated and their lengths are passed. |
| `crates/rigel-workspace/src/response_cache.rs:158` `Mmap::map` | 1 | Acceptable: files are only replaced by rename. Outside truncation of the cache directory could cause SIGBUS (local, same user). |
| `apps/rigel-desktop/src/json.rs:51` `from_utf8_unchecked` over mapped bytes, `:90` `Mmap::map` | 2 | Acceptable, with the same assumption: the mapped bytes were UTF-8-validated and app-owned files are not rewritten. If a file were modified externally after validation, `from_utf8_unchecked` would be undefined behaviour (P4, local only). |
| `apps/rigel-desktop/src/sys.rs:10,45,70` (`task_info`, `proc_pid_rusage`, `getrusage`) | 3 | Sound: plain data, zeroed structs. |
| `apps/rigel-desktop/src/panels/host.rs:412` `localtime_r` | 1 | Sound. |
| `apps/rigel-desktop/src/startup_error.rs:90,97` `MessageBoxW` | 2 | Sound. |
| `apps/rigel-desktop/src/qa/mouse.rs` (objc_msgSend transmutes; 30 sites) | 30 | Plausibly sound and reachable only with `--qa=<id>`, but compiled into release builds. Signatures were not checked against the AppKit ABI one by one. Low risk. |
| `apps/spike-gpui/src/sys.rs:9,31`, `apps/spike-iced/src/bench.rs:94` | 3 | Spike or benchmark apps, not shipped. Sound. |
| `std::env::set_var` in tests: `crates/rigel-cli/src/cmd_messaging.rs:904`, `crates/rigel-mcp/tests/mcp.rs:357,669,697`, `tests/common/mod.rs:101`, `tests/security.rs:34` | 6 | Test-only. Calling `set_var` while other test threads may call `getenv` (for example reqwest reading proxy variables) can be undefined behaviour on glibc. "No other test reads this variable" is not the actual safety condition. P4. |

## Findings

### security-01: `rigel test auth` ignores workspace trust and runs an untrusted collection with full trust

- **Severity:** P2
- **Status:** Verified (code trace)
- **Component:** `crates/rigel-cli/src/cmd_check.rs` (`test`), `crates/rigel-engine/src/checks/authsec.rs`
- **Evidence:**
  - `cmd_check.rs:518-525` builds `SendOptions { environment: env_a, base_dir: args.collection, …, ..Default::default() }` and never calls `cmd_trust::decide`.
  - `SendOptions::default()` sets `trust: Trust::Full` (`crates/rigel-engine/src/single.rs:135`).
  - `authsec.rs:426` clones `opts.base`, and `:514` calls `send_one(…, &send)`. The trust value passes through unchanged.
  - The only restricted-mode protections are in `send_one` (`single.rs:879`, "restricted mode: no network overrides, no file reads, no scripts") and `aliases_for` (`single.rs:56`). With `Full`, these all apply as written in the cloned collection: a request's `settings.network` proxy, `verify_tls = false`, the environment's `[hosts]` aliases, and file or binary body reads from inside the collection.
  - Scripts are off (`base.run_scripts = false`), but the secrets are filled from `RIGEL_SECRET_<ENV>_<KEY>` / `RIGEL_SECRET_<KEY>` (`cmd_check.rs:461-479`).
- **Impact:** A hostile cloned collection run with `rigel test auth --as staging` can send the user's real tokens through an attacker's proxy, with certificate checks off, or to an address chosen by `[hosts]`. It gets no restricted-mode warning. This is threat model boundary 1 ("Collections from untrusted repositories").
- **Suggested fix:**
  - Add `--trust` to `AuthArgs` and set `base.trust = cmd_trust::decide(&args.collection, args.trust)`, with the same notice that `rigel run` prints.
  - Consider making `Trust::Restricted` the `Default` for `SendOptions`/`RunOptions`, so a missed call site fails closed.
- **Suggested regression test:** A CLI test with an untrusted temporary collection whose request has `settings.verify_tls = false` and a proxy that points to a local listener. Assert that `rigel test auth` never connects to the proxy and that the "ignored: workspace not trusted" warning appears.

### security-02: Python sandbox reaches native `_thread`, `time` and `_io`, and its 64 MB memory cap is not a hard cap

- **Severity:** P3
- **Status:** Verified (reproduced with the installed `rigel 0.9.0-beta.3`)
- **Component:** `crates/rigel-script/src/python/prelude.py:2533-2640`, `python/alloc.rs`, `python/mod.rs`
- **Evidence:**
  - `SECURITY.md` says "native `posix`/`_io` modules unreachable (sys.modules scrubbed, guarded `__import__`…)". In practice, `object.__subclasses__()` still lists `BuiltinImporter` and `FrozenImporter`.
  - In a trusted test file, `BuiltinImporter.find_spec` found `_io, time, _imp, marshal, _weakref, atexit, errno, _sre, …, gc, _stat`, and `FrozenImporter` found `_thread, _frozen_importlib, _frozen_importlib_external`.
  - `FrozenImporter.load_module('_thread')` and `BuiltinImporter.load_module('time')` both succeed. A script can also replace `builtins.__import__` (the `builtins` module is allowed), which defeats `_guard_import` for imports the interpreter makes internally. With that, `_thread.start_new_thread` ran a worker thread.
  - `_io.open('/etc/hosts')` failed with `UnsupportedOperation` (no `FileIO`), so I found **no** file, process or network escape.
  - Memory cap: `x = b'\x01' * (1024*1024*1024)` with the default `memory_bytes = 64 MiB` (`lib.rs:208`) reported `MemoryError: script exceeded its memory limit`, but only after the process reached **1.11 GB maximum RSS** (`/usr/bin/time -l`). `alloc.rs` only raises a flag, which the watcher turns into an exception between bytecodes.
  - Long native operations cannot be interrupted. `mod.rs:113-121` leaves the thread running after the timeout ("its thread is left behind").
- **Impact:** A trusted script, or a dependency it loads, can allocate far more than the cap and crash the CLI or desktop process. It can also leave a CPU-bound thread running inside the long-lived desktop app. The threat model's claims are stronger than the implementation. File, process and network isolation still holds in the build I tested.
- **Suggested fix:**
  - Remove or neuter `BuiltinImporter` and `FrozenImporter`, for example by deleting `load_module`, `create_module` and `exec_module` from those classes in the prelude, or by building RustPython without frozen `_thread`.
  - Make `builtins.__import__` non-replaceable, or re-check it from the host.
  - Make `CountingAlloc` fail (return null) once the limit plus some headroom is exceeded, so large single allocations fail at once.
  - Correct the claim in `SECURITY.md`.
- **Suggested regression test:** Extend `sandbox_escape_attempts` (`crates/rigel-script/tests/python.rs`) to assert that `FrozenImporter.load_module('_thread')` and `BuiltinImporter.load_module('_io')` fail. Add a test that `b'x' * (512 << 20)` under a 16 MiB limit fails without process RSS growing by more than about 64 MiB.

### security-03: Creating a collection inside an open project silently trusts the whole project, and imports are auto-trusted

- **Severity:** P2
- **Status:** Verified (code trace)
- **Component:** `apps/rigel-desktop/src/new_collection.rs`, `crates/rigel-cli/src/cmd_new.rs`, `crates/rigel-workspace/src/trust.rs`
- **Evidence:**
  - Desktop: `new_collection::create` takes `project_root = find_project(&root)` and then calls `trust_created(&project_root)` whenever `project_root != root` (`new_collection.rs:222, 241-244`). Inside an open project, the dialog's parent is `<project>/collections` (test `inside_a_project_it_goes_under_collections_and_shares_environments`, `:1135`).
  - `TrustStore::is_trusted` treats every descendant of a trusted path as trusted (`trust.rs:101-107`, `root.starts_with(&e.path)`). The app looks trust up on `project.project_root` (`app.rs:2747`).
  - So adding one new collection to a cloned, untrusted project turns on scripts, proxy and TLS overrides, `[hosts]` and secret references for every collection in that project.
  - CLI: `rigel new <path>` calls `cmd_trust::trust_new(path)` (`cmd_new.rs:173`). For `rigel new .` inside a cloned project, `path` is the cloned project root.
  - Imports: `import_into` says it is "trusted (the user imported it)" and calls `trust_created(&root)` (`new_collection.rs:186-212`). The doc comment of `trust_created` says the opposite: "Imports are not 'created': their content comes from someone else and stays restricted" (`apps/rigel-desktop/src/trust.rs:90-91`).
  - The CLI (`decide(dir)` on the collection directory) then runs an imported third-party Postman collection's `pm.*` scripts without `--trust`.
- **Impact:** Trust is granted as a side effect of an unrelated action, with no prompt. Content the user never reviewed (a cloned repository, a downloaded Postman export) gets full trust, including scripts with `pm.sendRequest` and `pm.vault.get`. This undermines the restricted-mode boundary the threat model relies on.
- **Suggested fix:**
  - Trust only the directory that was actually created: the new collection `root`, never an existing ancestor project, and never a directory that held content before.
  - Do not auto-trust imports. Either keep them restricted, or trust them only when the import contains no scripts, network settings or file references.
  - Make the doc comment and the behaviour agree.
- **Suggested regression test:** A desktop unit test: create a project, leave it untrusted, call `create(&project/collections, "x", …)`, and assert that `WorkspaceTrust::open(&project).level() == Restricted`. A CLI test: `rigel new .` in an untrusted project leaves the trust store without that project root. An import test: after `import_into` with a collection that has scripts, `decide(root, false) == Restricted`.

### security-04: MySQL classifier treats `--x` as a comment, but MySQL only does so when `--` is followed by whitespace

- **Severity:** P3
- **Status:** Suspected (lexer traced; no live MySQL)
- **Component:** `crates/rigel-db/src/classify.rs:192`
- **Evidence:**
  - `lex` treats `(ch == '-' && next == Some('-'))` as a line comment in every dialect.
  - MySQL and MariaDB start a comment only with `-- ` followed by whitespace or a control character. For them, `SELECT a--1 INTO OUTFILE '/tmp/x' FROM t` means `a - -1 … INTO OUTFILE`, but the classifier sees only `SELECT a` and returns `ReadOnly`.
  - Multi-statement smuggling (`SELECT 1--1;SET SESSION TRANSACTION READ WRITE;DELETE …`) is likely blocked, because `run_query` prepares the statement first (`sqlx_common.rs:120-149`). MySQL's COM_STMT_PREPARE refuses multiple statements, even though sqlx enables `CLIENT_MULTI_STATEMENTS`.
  - The `SET SESSION TRANSACTION READ ONLY` session (`mysql.rs:217`) still blocks DML. It does not block `SELECT … INTO OUTFILE/DUMPFILE` (a file write on the server when the account has `FILE`) or `FOR UPDATE` locks.
  - MSSQL has no session-level read-only fallback at all (`classify.rs:8` mentions only Postgres, MySQL and SQLite).
- **Impact:** A statement classified as read-only can write a file on the database server, or take locks. The classifier also decides when to ask a person before a write (the MCP and agent path), so a misclassification skips that confirmation.
- **Suggested fix:** For `Dialect::MySql`, recognise `--` as a comment only when the next character is whitespace or a control character, or end of input. Keep `Generic` conservative by treating `--x` as code.
- **Suggested regression test:** `assert!(classify("SELECT a--1 INTO OUTFILE '/tmp/x' FROM t", Dialect::MySql).is_write())` and `assert!(classify("SELECT 1--1\n", Dialect::MySql) == ReadOnly)`.

### security-05: SECURITY.md threat model is stale on several points

- **Severity:** P3
- **Status:** Verified
- **Component:** `SECURITY.md`
- **Evidence:**
  - Open gap 10 says "no release key exists yet (`RELEASE_KEYS` is empty, so builds refuse every manifest)", but `crates/rigel-update/src/keys.rs:17` holds one key.
  - Open gap 11 says database connections and plugins "exist only as rules", but `crates/rigel-db` (read-only sessions plus a classifier) and `crates/rigel-plugin` (wasmtime host) are implemented and shipped. Neither has a row in the threats table.
  - Open gap 3 says the cross-org account takeover is fixed only on a parked branch, but `main` has `oidc.rs:939` "Never links by email" with that logic. Whether the remaining `srv.*`/`ent.*` defects are open was not re-verified.
  - The Python row overstates the isolation (security-02). The auto-trust behaviour (security-03) is not mentioned.
- **Impact:** Users and the 1.0 release decision rely on an inaccurate threat model.
- **Suggested fix:**
  - Re-baseline `SECURITY.md` at the release commit.
  - Add threat rows for `rigel-db` and `rigel-plugin`.
  - Correct the update-key status and the server status.
  - Describe how trust is inherited by subdirectories and when the app grants trust automatically.
- **Suggested regression test:** None (documentation). Optionally a CI check that `RELEASE_KEYS.is_empty()` matches the wording in `SECURITY.md`.

### security-06: The install script trusts same-origin SHA256SUMS only and is not wrapped against truncated `curl | sh`

- **Severity:** P4
- **Status:** Verified
- **Component:** `scripts/install.sh`, `scripts/install.ps1`
- **Evidence:**
  - `install.sh:203-215` downloads `SHA256SUMS` from the same `$base_url` as the artifacts and compares hashes. No Ed25519 signature (the update key exists, `keys.rs:17`) or build-provenance attestation is checked. `install.ps1:118-133` does the same.
  - The script runs top-level code directly under `set -eu`, with no `main() { …; }; main "$@"` wrapper, so a truncated download is executed as far as it got.
  - The `grep " \*\{0,1\}$1\$"` lookup treats the dots in asset names as regex wildcards (harmless in practice).
- **Impact:** The checksums protect against corruption, not against a compromised release or a rewritten download URL. The ADR 0018 signing key is not used on first install.
- **Suggested fix:**
  - Wrap the script body in a function that is called on the last line.
  - Optionally verify an Ed25519-signed `SHA256SUMS.sig` (the same key as updates), or document `gh attestation verify` as the strong path in `docs/install-verify.md`.
- **Suggested regression test:** A shellcheck plus bats test that a script cut off half-way does nothing. A test that a tampered `SHA256SUMS` without a valid signature is refused, if a signature check is added.

## Not covered or blocked

- **MCP** (`crates/rigel-mcp`): out of scope; another reviewer covers it.
- **rigel-server**: only partially covered. I checked authentication, SQL string building and OIDC email linking, and ran a heuristic sweep that every handler taking `AuthCtx` mentions an authorization check. I did not trace the RBAC matrix per action, SAML `xmldsig.rs`, SCIM authorization, runner tokens (`jobs/runner_auth.rs`), the audit-chain hash construction or retention anchors. These need a dedicated server review before any deployment claim.
- **Python escape through `_frozen_importlib_external`, `marshal` and `gc`**: partly probed (`_imp` was refused). I did not fully explore `marshal.loads` with crafted code objects, or `gc.get_objects()` reaching host-side objects such as `_host` closures.
- **Desktop UI flows** were not run (no attended screen). Trust behaviour there is from code only.
- **Windows-only paths** (DPAPI behaviour, `install.ps1` execution) were reviewed by reading only. No Windows host was available.
- **Diagnostics scrubber** (`crates/rigel-diag/src/scrub.rs`): it masks environment values, URLs, `rigel-secretscan` detectors and the home path. It does not know vault or keychain secret values, so a panic message that contains a non-pattern secret would rely on the user reviewing the report. Nothing is sent automatically. Not raised as a finding.
- **`grid 0.18.0` (GHSA-38c5-483c-4qqp)** reachability through gpui/taffy was not analysed.
- I did not check the `qa/mouse.rs` objc signatures one by one.
