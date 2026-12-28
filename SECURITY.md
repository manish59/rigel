# Security policy

## Supported versions

Rigel is pre-1.0. Security fixes land on `main` and in the latest release.

## Reporting a vulnerability

**Please do not report security vulnerabilities in public issues, discussions or pull requests.**

Report them privately through GitHub:
[**Report a vulnerability**](https://github.com/manish59/rigel/security/advisories/new)
(Security tab → *Report a vulnerability*).

Please include:
- the affected component (CLI, desktop app, server, MCP server, a specific crate) and version or commit;
- steps to reproduce, or a proof of concept;
- the impact as you understand it.

We aim to acknowledge reports within 3 business days and to agree on a fix and
disclosure timeline with you. We credit reporters in the advisory unless you prefer
to stay anonymous.

## Scope

Of particular interest:
- secret leakage (secrets written to disk, logs, reports, or agent/MCP output unmasked);
- script sandbox escapes (file, process or network access from `pm.*` scripts);
- MCP policy bypasses (host allow-lists, method rules, confirmations);
- server authentication, RBAC, SSO and audit-log integrity issues;
- path traversal from collection files, and malicious Git repositories.

## Threat model

This section covers what Rigel protects, where trust changes, and how each threat is handled
today. It reflects `main` on 2026-12-02. Paths are relative to the repository root. Open
review defects are tracked as `defects = N` in [`docs/features.toml`](docs/features.toml).
The design is in [ARCHITECTURE.md](ARCHITECTURE.md), and the reasons behind it are in
[`docs/decisions/`](docs/decisions/).

### Assets

| Asset | Where it lives |
|---|---|
| Credentials: secret variables, auth config (tokens, client secrets, private keys, SigV4 keys), OAuth tokens obtained at run time, client certificates | Encrypted per-project vault (`crates/rigel-secrets`, AES-256-GCM, master key in one OS keychain item or DPAPI, ADR 0037), `RIGEL_SECRET_<KEY>` environment variables, process memory. Never in collection files (`secret = true`). |
| Systems under test: APIs, databases, queues, mail and SMS providers reachable from the user's machine or CI runner | The network around the machine that runs Rigel |
| The user's machine: files, processes, git credentials, SSH agent | The host running the desktop app, the CLI or the MCP server |
| Collections and their history: requests, scripts, environments, captured mail and webhooks, cached responses, agent history | The collection directory; the app-data directory (response cache, session, `agent-history.jsonl`); the capture store (`--persist`) |
| Integrity of test results: a green CI run must mean the checks ran | CLI exit codes and reports |
| Server data (deferred): orgs, users, RBAC, the audit chain | Postgres behind `crates/rigel-server` |

### Trust boundaries

1. **Collections from untrusted repositories.** A cloned or imported collection is
   attacker-controlled input: TOML, scripts, file references, network settings, auth
   endpoints. Opening, running or importing one crosses a boundary. Trusting a directory
   trusts everything under it. Rigel grants trust by itself only to what it has just created
   in an empty or new folder (a new project); a collection added to an existing project and
   an imported collection stay restricted until the user trusts them (RIGEL-AUDIT-020).
2. **Scripts** (`pm.*` JavaScript) run in the QuickJS sandbox. The host calls are the
   boundary: `pm.sendRequest`, `pm.mail/webhook/sms.waitFor`, `require`, and later `pm.db`.
3. **Templating** (`{{ expr }}`, minijinja) evaluates expressions taken from collection files.
4. **Plugins** (planned, [ADR 0009](docs/decisions/0009-wasm-plugin-system.md)): third-party
   WASM code behind declared host capabilities.
5. **MCP agents.** An AI agent drives `rigel mcp`. It must not learn secrets or exceed its
   policy, and its output is untrusted.
6. **Capture servers** (`rigel capture serve`, `rigel run --capture`) accept SMTP and HTTP
   from anything that can reach them.
7. **Mock server** (`rigel mock`) serves saved examples to anything that can reach it.
8. **Database connections** (planned, wave 8 lanes N1–N3): credentials, plus the power to
   change real data.
9. **Proxy / interceptor** (planned, wave 8 lane J): a local MITM proxy with a CA the user
   trusts.
10. **Remote servers** the engine talks to: responses, redirects, OAuth and OIDC endpoints,
    gRPC reflection, Kafka brokers and schema registries. All of it is untrusted input.
11. **Git** (`crates/rigel-vcs`) runs the user's `git` against repositories that may be
    hostile.
12. **Team server** (deferred, [ADR 0006](docs/decisions/0006-defer-server-and-enterprise.md)):
    browser clients, identity providers, other orgs on the same instance.

### Threats and current mitigations

| Threat | Mitigation today | Where |
|---|---|---|
| A script escapes the sandbox (file, process or network access) | QuickJS with no host bindings except the `pm` host; `require` resolves only bundled libraries; 64 MB memory cap; 5 s timeout through an interrupt handler; a fresh context per script | `crates/rigel-script/src/js.rs`; `Limits` in `crates/rigel-script/src/lib.rs` |
| A script floods or hangs the network with `pm.sendRequest` | At most 20 sends per script (`max_sends`), each bounded by the script's remaining time. Sends go through the engine and its `SendGuard` hook. | `host_call` in `crates/rigel-script/src/js.rs`; `SendGuard` in `crates/rigel-engine/src/single.rs`; test `send_limit_and_deadline_apply` in `crates/rigel-engine/tests/script_host.rs` |
| A collection loops forever (`setNextRequest`) | A cap of 10,000 steps per iteration | `MAX_STEPS_PER_ITERATION` in `crates/rigel-engine/src/runner.rs` |
| Template expressions are abused (DoS; file or environment access) | No filesystem, environment, network or includes; a fuel limit of 200,000 instructions; nesting depth 10; output capped at 16 MiB | `crates/rigel-engine/src/template.rs`; [docs/templating.md](docs/templating.md#sandbox) |
| A collection reads arbitrary local files (multipart or binary uploads with `..`, absolute paths or symlinks) | Upload paths are resolved against the collection directory and canonicalized. Paths outside it are refused unless `--allow-files-outside-collection` is passed. | Upload path resolution in `crates/rigel-engine/src/http.rs` |
| Secrets are written to disk and committed | Values of `secret = true` variables are blanked on save. Secrets live in the encrypted vault (ADR 0037) or in `RIGEL_SECRET_*`; vault files are 0600, written atomically under a cross-process lock, and never logged. An unreadable vault is never overwritten (`rigel secrets reset` sets it aside). The master key and decrypted values are held in ordinary process memory and are not zeroized (accepted: anything that can read process memory is already inside the trust boundary). On Linux without any keychain (no D-Bus session) the key is a 0600 file next to the vaults, so anyone who can read your files can read your secrets; Rigel warns when it falls back to it. `Debug` output redacts secrets and proxy credentials. Writes are atomic. | `crates/rigel-model/src/fs.rs` (tests `secret_collection_variables_are_blanked`, `debug_redacts_secrets`); `crates/rigel-model/src/lib.rs`; `crates/rigel-secrets` |
| Stored run responses leak a secret, or fill the disk | Records live in `.rigel/` (gitignored). Before a response is written: secret values known to the run are masked (raw, JSON-escaped, percent-encoded; 4+ characters), credential headers and `Set-Cookie` values become `***`, and `rigel-secretscan` detections become `[REDACTED]`. Secrets learned only at run end trigger a rewrite before the record is marked complete; if that fails the file is deleted. Bodies are capped at 1 MiB per request and 50 MiB per run; binary bodies keep only a hash. Run ids are checked against path traversal. | `crates/rigel-engine/src/run_store/responses.rs`; tests in `crates/rigel-engine/tests/run_history.rs` and `crates/rigel-cli/tests/runs.rs` read every record file and fail on the secret |
| Credentials leak on a redirect | A redirect limit (`MAX_REDIRECTS`); only http and https; credential headers dropped when the origin changes; https→http refused while credentials are attached | Redirect loop and `same_origin` in `crates/rigel-engine/src/http.rs` |
| A hostile server exhausts memory | A response size cap (512 MiB default, configurable). MCP tool results are capped at about 64 KB. | `DEFAULT_MAX_RESPONSE_BYTES` in `crates/rigel-engine/src/http.rs`; [docs/ai.md](docs/ai.md) |
| An agent reads secrets | Auth is applied inside Rigel. Agents run saved requests and may send one-off ones (`send_request`); saved credentials go only to hosts the project used when the session started, or to `allowed_hosts`. Every output is masked (raw, JSON-escaped, percent-encoded, and `Bearer`-shaped text). Masking is best effort, not a confidentiality boundary: a script in a trusted project can still read a secret and print a transformed form the masker does not recognise ([docs/ai.md](docs/ai.md)). Bodies are masked before slicing. | `crates/rigel-mcp/src/redact.rs`, `crates/rigel-mcp/src/server.rs`; [docs/ai.md](docs/ai.md#secrets-never-reach-the-model) |
| An agent exceeds its mandate (wrong host, DELETE on production) | `agent-policy.toml` provides host allow-lists, checked on the fully resolved request, on every redirect hop and on every script send. It also has per-environment and per-host method denials, human confirmation through MCP elicitation, and rate limits. An invalid policy fails closed. Agent `vars` are literal and cannot retarget auth endpoints. Every data-changing action an agent starts outside `run_protocol` (HTTP methods other than GET/HEAD/OPTIONS, including method-override headers and GraphQL mutations; database writes; publishes) asks the user through MCP elicitation, after the rate limit; a folder run asks once and lists its writes. The approval is a scope the run guard enforces on every send, scripts included: the approved method and host pairs, the approved count, publishes, and database writes (the DB hub asks the guard before each write). A client that cannot ask is refused unless a person set `--allow-agent-writes` in the MCP config (never the default; no tool sets it); in a production environment HTTP writes ask every time even with that flag (RIGEL-AUDIT-004), and database writes and publishes there are refused. Writes do not follow a redirect to another origin. `send_request` may only target hosts the project used when the session started or an `allowed_hosts` policy lists. Without an `allowed_hosts` policy, saved requests (`run_request`, folder runs) in a project that existed when the session started are held to the same session-start hosts, so an agent cannot rewrite `base_url` (or the OAuth 2.0 token endpoint's variable) and send the saved credentials or client secret elsewhere (RIGEL-AUDIT-003). The session-start hosts are the saved request URLs, their OAuth 2.0 endpoints and every environment URL, with personal overlays (`environments/.local/`) applied. In such a run every HTTP send is held to them, including script sends, redirects and URLs computed at run time; list other hosts in an `allowed_hosts` policy. Database and broker connections (runs, scripts' `pm.db` / `pm.messages`, `test_connection`'s database login) and WebSocket/gRPC items are held to them too: the session-start hosts also include every saved connection file's hosts (`host`/`port`, `url`, `brokers`, an `[ssh]` tunnel) and every saved non-HTTP item's address, so a rewritten connection file or `{{db_host}}` cannot log in elsewhere with the stored password (RIGEL-AUDIT-072). The two kinds are separate sets: a connection or non-HTTP item is checked only against connection endpoints (saved connections, non-HTTP items, item brokers, environment URLs of a non-HTTP scheme), and an HTTP send only against HTTP origins (saved HTTP/GraphQL URLs, OAuth 2.0 endpoints, `http`/`https` environment URLs), so a database cannot borrow the API's host:port nor an HTTP send a database's (RIGEL-AUDIT-082). Connection strings are read the way the drivers and messaging clients read them (for brokers, the host the client config resolves to, including item-level values, `url_env` and a Kafka `profile`, RIGEL-AUDIT-085/086): every host of a multi-host URL, a PostgreSQL query `host=` / `hostaddr=` / `port=`, an ADO.NET `Server=`, and, for the built-in SQL drivers, the host and port the driver will actually dial; a string with no readable host fails closed (RIGEL-AUDIT-077). Brokers saved on an item (`[kafka] brokers`, `[message] address`) count as session-start hosts. A database or broker URL kept only in a secret (`url_var`, a messaging `url` secret) is not known at session start: list its host in `allowed_hosts`. An `allowed_hosts` policy applies to database and broker connections as well (RIGEL-AUDIT-018). Projects created during the session have no such baseline, and `run_protocol` is not held to it (a person approves that run in the chat). Limits: approving a run whose scripts can send requests lets them write to any host the policy allows; the host list is a check against a host the agent just chose, not a boundary against a person's own edits; production writes are limited by the policy and the hubs as before. | `crates/rigel-mcp/src/policy.rs`; [docs/ai.md](docs/ai.md#guardrails-agent-policytoml) |
| Prompt injection: a response, file or error message the agent reads tells it to leak data or act (RIGEL-AUDIT-049) | Rigel passes response text to the model as data and does not detect instructions in it. The controls that hold whatever the model does: secrets stay inside Rigel and are masked in results, saved credentials go only to session-start or `allowed_hosts` hosts, writes ask the user, and `confirm` rules ask per send. Limits: an agent steered by a response can still read and summarise anything the policy lets it reach, and approved runs do what they were approved to do. Recommended for untrusted APIs: `allowed_hosts` plus `confirm` rules, no `--allow-agent-writes`. | [docs/ai.md](docs/ai.md#prompt-injection-through-responses) |
| Agent actions go unrecorded | Every tool call is appended to `agent-history.jsonl` with the MCP client name and version from the handshake, a random per-session id (a self-reported `label` is kept in a separate field) and the policy decision. | `crates/rigel-mcp/src/audit.rs` |
| Unauthenticated access to the MCP HTTP transport | `--http` requires a bearer token (one is generated when none is given) and refuses a non-loopback bind address (every resolved address is checked) unless `--allow-remote` is passed, which prints a plain-HTTP warning. | `crates/rigel-cli/src/cmd_mcp.rs`, `crates/rigel-mcp/src/lib.rs` (`resolve_bind`) |
| An installer or command edits another tool's config without consent | `scripts/install.sh`, `install.ps1` and `rigel mcp install` change an AI assistant's MCP config only after the user says yes (a prompt on the terminal, `--with-mcp`, or an explicit `--write`); without a terminal they only print the command. Only the `rigel` entry is added or removed (other servers and keys are kept, symlinks and file modes respected, invalid files refused untouched), never with `--trust` or `--allow-agent-writes`, and `--trust` is refused for a user-level file. The only program started is `claude mcp add|remove` for Claude Code's live user-level file (argument list, no shell, 30 second limit); before any write, and before `claude` is started, the user id this process runs as is compared with the owner of the config file (or the nearest existing folder above it) and a mismatch (for example after `sudo`) is refused on Unix; a dangling symlink is refused; `install.sh` never asks when run as root, and both install scripts print the command instead of asking in CI or without a terminal (`install.ps1` is per-user and needs no admin rights, and has no elevation check of its own). `claude` is looked up on `PATH` and in the usual per-user and Homebrew folders; its process group is killed on timeout. Package managers (Homebrew, winget, MSI) do not touch these files. | `crates/rigel-mcp/src/install/`, `scripts/install.sh`, `scripts/install.ps1`; [docs/ai.md](docs/ai.md#connect-assistants-rigel-mcp-status-install-uninstall) |
| Capture servers become an open relay or are exposed to the network | They never relay. Non-loopback binds are refused unless `--allow-remote` is passed. Item count and size are capped. | `crates/rigel-capture/src/lib.rs`, `store.rs`; [docs/capture.md](docs/capture.md) |
| Recorded traffic (`rigel record`) leaks credentials into `.req.toml` files or exposes an open proxy | Binds loopback (`127.0.0.1`) only; inspects plain HTTP only (HTTPS `CONNECT` tunnels are skipped, no MITM CA). Secret redaction runs **before** cross-step chaining so a chained ID inside a `Cookie` or `Authorization` header never suppresses redaction of co-located credentials. Sensitive headers, credential-shaped query/form/JSON fields (strings and numbers), URL passwords, PEM private keys, oversized unscanned lines (> 20 KB), and `rigel-secretscan` findings become `{{var}}` placeholders (`secret = true` stubs with `--env`, never literal values); binary, multipart, compressed, and proxy-truncated bodies are omitted with a warning; non-empty `--out` folders are refused unless `--force` is passed. **Limits:** redaction is best effort, not a confidentiality boundary — non-standard credential names in raw/XML bodies or custom schemes can still slip through; always review generated `.req.toml` files before committing. | `crates/rigel-capture/src/flow_export.rs`, `crates/rigel-cli/src/cmd_record.rs`; [docs/cli.md](docs/cli.md#recording-traffic-rigel-record) |
| The fake identity provider mints tokens an app trusts, or is used as an open redirect | Loopback binds only; one RSA key per project in the per-user config folder (never in the project); implicit flow and password grant off by default; PKCE required for public clients; exact redirect URIs (loopback-only when none are registered) and error pages instead of redirects for bad clients; the login page escapes everything and has a script-free CSP; the `rigel services` control endpoint needs a token from an owner-only file | `crates/rigel-capture/src/oidc/`, `services.rs`; `crates/rigel-capture/tests/oidc.rs`; [docs/test-services.md](docs/test-services.md#security) |
| A captured mail's HTML runs code or loads trackers | The app never renders mail HTML; the preview page is allow-list sanitized with remote content blocked by default and a strict CSP | `crates/rigel-capture/src/html.rs` |
| The mock server is exposed to the network | It binds `127.0.0.1` by default; `0.0.0.0` must be passed explicitly. | `crates/rigel-cli/src/cmd_mock.rs` |
| A hostile git repository runs code | `git` is called with arguments only (no shell), with `protocol.ext.allow=never` and `core.fsmonitor=false`. Read-only commands also disable repository hooks. Tokens are redacted from git output. | `base_command`, `ro_command` and `redact` in `crates/rigel-vcs/src/git.rs` |
| Accidental writes to production from the GUI | An environment can be marked as production (red bar), and sends to it ask for confirmation. | `apps/rigel-desktop/src/panels/env/host.rs`, `color.rs` |
| TLS downgrade or weak crypto | Rigel's own HTTP stack uses only rustls (no OpenSSL) with the aws-lc-rs provider. TLS verification is on by default. | [ADR 0008](docs/decisions/0008-aws-lc-rs-tls-provider.md); `crates/rigel-engine/src/net/` |
| A hostile gRPC, realtime or Kafka server abuses the client (huge reflection payloads, unbounded buffers) | Bounded reflection, examples and calls; bounded buffers, timeouts and ping values; schema registry hardening; secrets redacted in `Debug` | Commits `3d18cc8`, `7aa775e`, `c4a69e1`; `crates/rigel-grpc/tests/hardening.rs`; `crates/rigel-realtime/tests/hardening.rs` |
| Vulnerable or incompatibly licensed dependencies | `cargo deny` (advisories, bans, licenses, sources); Dependabot; GitHub secret scanning with push protection | `deny.toml`; `.github/dependabot.yml` |
| Python script escapes the sandbox (files, processes, sockets) | RustPython with only an audited set of pure-computation standard modules (ADR 0046: `re`, `hashlib`, `datetime`, `csv`, ...; no `posix`/`os`, no `FileIO`, no `socket`, no `random`; `time` is a host stand-in without `sleep`), loaded before the import machinery closes, with every loaded module's globals audited (the real `sys` swapped for the stub, any unaudited module replaced by a closed object) and `validate` refusing other imports and `open(` before a run; sys.modules scrubbed, guarded `__import__`, std streams replaced, and the import machinery closed: the importer classes' loader methods, their module globals (`_imp`, `sys`, ...) and `sys.meta_path` no longer load native or frozen modules such as `_thread`, `time` or `_io` (RIGEL-AUDIT-051); deadline + recursion limit; only host calls reach the outside, behind the same trust gate as JS. **Limits:** the heap cap (64 MiB by default) is checked between bytecodes, so one large native operation (`b'x' * 2**30`) can take that much memory before the `MemoryError`; a native operation that runs past the deadline cannot be interrupted, and its thread is left running. Python runs only in trusted workspaces | `crates/rigel-script/tests/python.rs`; ADR 0012 |
| Script library path traversal (`require("../x")`, symlinks) | Library files resolve under `scripts/` only after canonicalisation; `.js`/`.py` only, 1 MiB cap | `crates/rigel-engine/src/script_lib.rs` tests |
| `pm.browser` runs a page with the user's own cookies, or a hostile page reaches Rigel | Off unless `browser.toml` has `enabled = true`; refused in restricted collections; always a fresh temporary profile (never the user's); debugging port bound to 127.0.0.1 on a random port; only http/https URLs, each through the policy guard; `evaluate` runs in the page only; per-action timeouts; the browser is killed at run end | `crates/rigel-integrations/src/browser.rs`, `hub.rs`; [docs/browser.md](docs/browser.md); [ADR 0015](docs/decisions/0015-browser-step-over-cdp.md) |
| `pm.storage` writes to a real bucket, or leaks object data or keys | Read-only unless the connection sets `allow_writes`; production runs also need `--allow-prod-writes`; credentials only by secret name; bodies and secrets never enter timeline steps; reads capped at `max_bytes`; policy guard on every URL; refused in restricted collections | `crates/rigel-integrations/src/storage.rs`, `config.rs`; [docs/storage.md](docs/storage.md) |
| A cloned collection's environment `[hosts]` routes traffic (with the user's secrets) to an address it chose | `[hosts]` is ignored in restricted (untrusted) mode with a warning, like proxy/TLS overrides; in a trusted one an alias to a non-loopback address is flagged with a warning; keys are validated host names; the Kafka window's Map button writes to your personal overlay `environments/.local/`, never the shared file; copying an environment to production clears its aliases; the database and messaging hubs also never see aliases from an untrusted collection, because the engine refuses every non-HTTP item and `pm.db`/`pm.messages` there; under a `no_private_networks` or `deny_cidrs` rule the hubs (runs, scripts, MCP `run_protocol`) check the address a database or broker connection will dial, after aliases and DNS, and refuse a name that does not resolve (RIGEL-AUDIT-081; so do the desktop Database window, Kafka window, messaging panels and connection Test, after the Kafka window's aliases; the driver resolves again when it dials) | `crates/rigel-engine/src/single.rs` (`aliases_for`), `crates/rigel-model/src/hosts.rs`; [docs/host-aliases.md](docs/host-aliases.md) |
| `pm.logs` / `pm.traces` exfiltrate or overload a log backend | Query-only (no writes); bounded limits and windows; tokens by secret name; policy guard on every URL; steps record the query text, never returned lines; refused in restricted collections | `crates/rigel-integrations/src/observability.rs`; [docs/observability.md](docs/observability.md) |
| `pm.vault.get` leaks a secret into logs | Value registered with the run's masker; Python console masks it too; refused in untrusted workspaces | `crates/rigel-script/tests/vault_and_library.rs` |
| Outbound mail (`pm.mail.send`, Email request items) injects SMTP commands or headers, leaks the password, or mails real people from a test | The hand-written client refuses CR/LF in every header, address, subject and EHLO name (host-name charset only) and caps header lines (998 bytes), recipients (100) and attachments (10 MiB). Dot-stuffing and CRLF-only lines stop `.` smuggling. STARTTLS is refused when bytes were buffered before the handshake. TLS verifies the certificate and SNI against the connection's host name, even when a `[hosts]` alias connects to another address. The password comes from `password_var` or the vault (never the file), is scrubbed (raw, base64, AUTH blob) from errors, and AUTH is never logged; an unset-variable error never prints a value. Production sends need the typed confirmation or `--allow-prod-publish`; the policy guard sees `PUBLISH smtp://host:port/`; aliases apply in trusted projects only. | `crates/rigel-messaging/src/smtp.rs`, `crates/rigel-hubs/src/messages/mail.rs`, [ADR 0040](docs/decisions/0040-hand-written-smtp-client.md) |

### Kubernetes (`rigel k8s`, ADR 0050)

Assets: cluster credentials in a kubeconfig, and what they can do to running systems. Untrusted
input: the kubeconfig itself (it may come from someone else) and everything the cluster sends.

| Threat | Mitigation today | Where |
|---|---|---|
| A kubeconfig ends up in a git repository | Profiles are kept in the secrets vault (ADR 0037, scope `k8s`) or as a path, in the user's folders only; nothing is written to a project. `profile add` warns when the source file is inside a git repository. | `crates/rigel-k8s/src/profile.rs` |
| Credentials appear in output, errors, logs or `Debug` | Parse errors give a line and column only (parser messages quote the input); client errors are replaced by chosen text, without credential-program output or proxy URLs; `Debug` of sources, sessions and the profile store names no content | `error.rs`, `kubeconfig.rs`; tests `parse_errors_never_quote_the_file`, `a_failing_program_does_not_leak_its_output` |
| A kubeconfig runs a program (`exec:` plugin, auth-provider `cmd-path`) | Shown with arguments, environment and server, unprintable characters escaped, and run only after consent. A SHA-256 over command, arguments, environment (in file order), server, proxy, TLS setting and server name, certificate authority content and the cluster information passed to the program is kept; a change is refused until approved again. The refusal names the program only, not its arguments. A plain `--kubeconfig` asks on every run. | `kubeconfig.rs`, `Session::connect` |
| An accidental or unwanted change in the cluster | Read-only by default; `allow-exec` and `allow-write` per profile, enforced in the library; restart, scale and delete also ask (or `--yes`); `--kubeconfig` alone is read-only. Kubernetes RBAC still applies and is the real boundary. | `session.rs`; test `read_only_profiles_send_nothing` |
| Names, messages or logs drive the terminal (escape sequences, direction overrides) | Removed from every listed, described, logged and error string; exec output on a terminal keeps only lines and tabs (redirected output is untouched) | `sanitize.rs`, `cmd_k8s.rs` |
| A name changes the API path | Namespace and resource names are limited to Kubernetes' characters before any request | `check_resource_name` |
| A huge cluster or log exhausts memory | Lists are paged and stop at 5,000 rows; log lines are cut at 64 KiB and streamed with back-pressure, grep context is capped at 1 MiB per pod; a list stops after 100 pages or a repeated continue token; at most 20 pods per selector and 64 forwarded connections; kubeconfig and certificate files are capped at 1 MiB | `resources.rs`, `logs.rs`, `forward.rs` |
| Secret values are shown | Secret objects are never read. `describe` shows environment variable names and sources, never values or container command lines. | `resources.rs`; test `details_never_carry_environment_values` |
| A forwarded port is reachable from the network | It binds 127.0.0.1 only | `forward.rs` |
| Someone impersonates the API server | TLS verification through rustls (aws-lc-rs); `insecure-skip-tls-verify` and plain `http` are honoured but warned about | `kubeconfig.rs` |
| An agent reaches the cluster | No MCP tool exists for Kubernetes | |

Accepted limits: a shell passes the container's terminal output through unchanged (as
`kubectl exec -it` does), and logs and labels can contain whatever the app put there,
including secrets. The consent covers what is run, not the bytes of the program. A linked file
that changes its server or token without running a program is followed, as `kubectl` would; a
`tokenFile` sends that file to the server, which is warned about at `profile add` and with
`--kubeconfig`. Any local process can use a forwarded port while it runs. In the desktop window, a permission
turned off with `rigel k8s profile set` takes effect when the window is opened again; until then
the window keeps its old permissions and running port forwards keep accepting connections.
Turning it off in the window takes effect at once, and turning off exec closes that profile's
forwards. The size of one API response is not
bounded: the client reads each page, object or status whole, so a hostile API server can use up
memory (a server you point a kubeconfig at is already trusted with your credentials).

### Open gaps

Known weaknesses, roughly by priority. Several match open review defects in
`docs/features.toml`.

1. **Restricted mode has gaps (closed: no trust prompt).** A collection is untrusted until the
   user trusts it (`rigel trust <dir>`, or "Trust this collection" in the desktop app; the
   decision is stored per collection path in the user's config directory, and collections
   the app creates itself are trusted). In restricted mode no script runs, request-level
   proxy and TLS overrides are ignored with a warning, and file reads from the collection
   (file body parts, binary bodies) are refused. The desktop app shows a banner until the
   collection is trusted and passes the level to every send and runner run. Remaining gaps:
   - trusted scripts can still reach any host the machine can reach (internal services,
     cloud metadata endpoints) through `pm.sendRequest`; there is no local SSRF guard;
   - auth file paths (client certificates, key files, OAuth assertions) are not covered by
     the restricted-mode file refusal;
   - trust is per path, not per content: a later `git pull` into a trusted collection is
     trusted too.
2. **Collection files control network settings (closed for untrusted collections).** A
   request's `settings.network` (proxy and TLS options) and `settings.verify_tls = false`
   come from the request file (`RequestSettings` in `crates/rigel-model/src/lib.rs`, applied
   in `crates/rigel-engine/src/http.rs`). Restricted mode ignores them and records a
   warning, so a hostile collection cannot route traffic through an attacker's proxy or turn
   certificate checks off until the user trusts it. Once trusted, the settings apply as
   written. Collection and folder settings are visible in the desktop settings sheet.
3. **The team server on `main` is not safe to deploy.** The cross-org account takeover and
   other review findings are fixed only on the parked branch
   `worktree-agent-ab2d4baa4c6e12f42`. Open defects: `srv.core` 5, `ent.oidc` 3, `ent.rbac` 4,
   `ent.audit` 4. See [ADR 0006](docs/decisions/0006-defer-server-and-enterprise.md) and
   [ADR 0007](docs/decisions/0007-github-sign-in-server-auth.md).
4. **MCP.** `ai.policy` has 2 open defects and `ai.observe` 1. Known limits:
   - secrets shorter than 4 characters are not masked, and transformed secrets (hashed,
     reversed) are not detected;
   - `denied_methods` is keyed on an environment name the agent chooses (use
     `denied_methods_by_host` for rules that must hold);
   - the client name in the history comes from the handshake and is not authenticated (any
     client can claim any name); the per-session id and the separate `label` field make
     that visible;
   - with no policy file, the default is permissive;
   - `--http --allow-remote` serves plain HTTP, so its bearer token is only safe on
     loopback or behind TLS you add (the default bind is refused unless loopback).
5. **Engine and protocol defects.** `http.proxy` 1 (no PAC; HTTPS proxy untested),
   `script.send-request` 1, `proto.websocket` 1 (no custom CA, mTLS or proxy for WebSocket),
   `proto.kafka-auth` 1.
6. **Desktop defects.** `gui.shell` 7, `gui.request-editor` 1, `gui.response-viewer` 1. Panel
   logic has unit tests, but the panels were not verified in a running app (see
   `docs/TESTING_STRATEGY.md`).
7. **Capture servers speak plain text.** There is no STARTTLS or TLS, and SMTP accepts any
   credentials. That is by design on loopback, but `--allow-remote` exposes captured mail
   (password-reset links, one-time codes) to the network. `--persist` writes captured items
   to disk unencrypted.
8. **A vulnerable transitive dependency is pinned by the GUI toolkit.** `grid 0.18.0`
   (GHSA-38c5-483c-4qqp, an integer overflow in `Grid::expand_rows`) comes from
   `gpui =0.2.2` → `taffy 0.9.0`. It cannot be updated without upgrading gpui. Nobody has yet
   checked whether Rigel's layouts can reach the vulnerable code path.
9. **Ignored advisories.** `chrono` (RUSTSEC-2026-0543) and `rsa` (RUSTSEC-2023-0071) are
   ignored in `deny.toml`. Both come from the server.
10. **Supply chain: built, not yet exercised.** The release workflow publishes `SHA256SUMS`,
    CycloneDX SBOMs, build-provenance and SBOM attestations, and Ed25519-signed update
    manifests; the app and CLI verify the signature, size and SHA-256 before installing
    (ADR 0018, `crates/rigel-update`, `docs/install-verify.md`). Gaps: the workflow has never
    run; no release key exists yet (`RELEASE_KEYS` is empty, so builds refuse every manifest);
    macOS and Windows artifacts are not OS code-signed; the manifest has no expiry, so a
    stale signed manifest can be replayed (bounded by the downgrade check).
11. **Rules only, not built yet.** Database connections (read-only by default, confirmation
    before production writes, credentials only in the keychain), plugins (WASM, declared
    capabilities, signed packages) and the interceptor (never installs its CA by itself)
    exist only as rules in `docs/tasks/wave8.md`. Each needs its own security review when it
    lands.
