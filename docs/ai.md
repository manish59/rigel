# Rigel for AI agents (`rigel mcp`)

`rigel mcp` is an [MCP](https://modelcontextprotocol.io) server that lets an
agent (Claude Code, Claude Desktop, any MCP client) call the APIs in your
collections. An agent can already run `curl`; Rigel earns a place in the middle
only if it makes agents **cheaper, safer and observable**. This page says what
it does, and what it measured.

## Setup

```sh
rigel mcp ~/work/my-api            # stdio (default), one or more collections
rigel mcp ~/work/shop --trust ~/work/shop   # a project root: every collection; trusted runs scripts and db/messages
rigel mcp ~/work/my-api --http 127.0.0.1:8808 --token "$TOKEN"   # streamable HTTP, bearer-protected
```

Claude Code / Claude Desktop (`.mcp.json`, or `claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "rigel": {
      "command": "rigel",
      "args": ["mcp", "/absolute/path/to/your/collection"]
    }
  }
}
```

Secrets are read from the environment as for `rigel run`
(`RIGEL_SECRET_<KEY>`), so put them in the server's `env` block, not in the
collection:

```json
{ "mcpServers": { "rigel": { "command": "rigel", "args": ["mcp", "/path/to/col"],
  "env": { "RIGEL_SECRET_API_TOKEN": "..." } } } }
```

For `--http`, send `Authorization: Bearer <token>` (printed to stderr if you do
not pass `--token` / `RIGEL_MCP_TOKEN`). `--http` only listens on a loopback address
(`127.0.0.1`, `::1`, `localhost`); `0.0.0.0`, `::` and LAN addresses are refused. To listen
elsewhere pass `--allow-remote`: Rigel then prints a warning, because the transport is plain
HTTP and the bearer token is the only protection (put TLS in front of it). Prefer
`RIGEL_MCP_TOKEN` over `--token`, which shows in `ps`.

## Tools

| Tool | What it does |
|---|---|
| `list_collections` | Served collections with request and environment counts. |
| `list_requests` | Tree of saved requests: name, method, URL, `path`. |
| `describe_request` | One request with `{{var}}` references (never values), plus the policy decision it would get. |
| `list_environments` | Environments and variable names; secrets are flagged, values never shown. |
| `run_request` | Runs a saved request by `path` or `name` (`env`, `vars`, `timeout`). Returns a **compact result** and a `response_id`. |
| `get_response` | Pulls only what is needed from a stored response: `jsonpath`, byte `range`, `headers`, or `grep`. |
| `run_collection` | Runs a folder or the collection (test scripts included); returns counts and **failures only**. |
| `history` | This session's last N calls (`all_agents=true`: every session). |
| `project_overview` | Authoring: environments (variable **names** only, secret ones flagged), connections (name, kind, family), collections with folders and items. |
| `create_item` | Write one item file (TOML text or a JSON object) into a collection folder, **validated first**. |
| `update_item` | Replace an existing item file, validated the same way. |
| `create_cross_test` | Write a cross-service test: a folder of numbered `http` / `db` / `message` / `redis` steps with Python test scripts; `save` passes values to later steps, `expect` checks them. |
| `validate` | The `rigel validate` report for the project or one file/folder. |
| `run` | Run an item or folder; one compact entry per step: ok, status, what was sent, failing assertions, output lines, end-to-end timeline; plus `what_this_tests` (the plain-English summary). |
| `summarize` | What a folder or item tests, in plain English (as `rigel summary`): one line per check, `no check` warnings, `custom logic, review the code` for code it does not recognise. |
| `prove` | Re-run a folder with deliberate faults (altered response, changed expected value, skipped step) and list every test that cannot fail (as `rigel prove`). Trusted projects only; refused in production environments. |
| `coverage` | Endpoints (OpenAPI or requests), tables, topics and keys: checked, called only, never touched (as `rigel coverage`). |

The server also offers the file-format guide as the resource `rigel://docs/file-format`
(text/markdown) and the prompt `write_rigel_tests`.

## Writing tests (the authoring loop)

Rigel's main job is cross-service testing: call an API, use its result to query the
database, then check Kafka or Redis. An agent writes these tests as **plain files** the user
sees in the app, edits, runs and commits with their own git tool:

1. Read [`docs/file-format.md`](file-format.md) (resource `rigel://docs/file-format`). New
   projects also get a short `AGENTS.md` at the root (written by `rigel new`, the desktop's
   "Create project here", import and scaffolding; never overwritten) pointing there.
2. `project_overview` to learn the environments, variable names and connections.
3. `create_item` or `create_cross_test`.
4. `validate` (or `rigel validate .` in a shell): every problem as `file:line`, a code and a
   fix hint (TOML errors, unknown keys, connections that do not exist, `{{var}}` inside SQL,
   params vs placeholders, script `lang`, variables no environment defines, literal secrets).
5. `run` the folder and fix what failed.
6. `summarize` to read back what the tests check (`create_cross_test` already returns it as
   `summary`), then `prove` to make sure they can fail. A test that still passes when the
   response is replaced checks nothing real.

Write guards:

- Validation runs **before** writing. Syntax and schema errors, unknown keys, `{{var}}` in
  SQL, a wrong params count, an unknown script language and **literal secrets** refuse the
  write (nothing is changed). Connections and variables that do not exist yet are returned
  as problems but do not block, so a test can be written before its connection file.
- Writes go only inside the collection: no `..`, absolute paths, hidden folders, symlinks,
  or the project's `environments/`, `connections/`, `data/` folders. Files are written
  atomically. `create_item` never overwrites (use `update_item`); `create_cross_test` refuses
  an existing non-empty folder.
- Results are secret-blind: names only, problems never quote values, and every result goes
  through the masker holding the project's secret environment values.
- `run` respects the agent policy (allowed hosts, denied methods, confirmations). Database
  and message backends are attached only for **trusted** projects (`--trust`); production
  database writes and publishes are refused there as in `rigel run`.
- There is no tool to create connections or environment variables: the agent tells the user
  which ones to add (the validator names them).

The desktop app has no file watcher. It reloads the collection from disk when its window
becomes active again (and with the palette command "Revalidate collection from disk"), so
files an agent wrote appear when the user switches back to Rigel. An open tab without edits
follows the file; a tab with unsaved edits keeps them and shows "Changed on disk: Reload /
Keep mine", and saving is refused until the user picks one.

Compact result of `run_request`: `status`, `time_ms`, `size`, `url`, the useful
headers (content-type, link, retry-after, rate-limit, ...), and the body as:

- the body itself when it is at most 1 KB;
- JSON: a shape summary capped at 1 KB: keys, types (`int`, `string`, ...),
  array lengths and one example element per array (`{"[]": 8000, "e": {...}}`);
- HTML: `<title>` and the first 300 characters of visible text;
- other text: length and first 300 characters; binary: a note.

The agent only invents `jsonpath` / `grep` arguments for what it needs next.
JSONPath supports `$`, `.key`, `['key']`, `[n]`, `[-n]`, `[a:b]`, `[*]`, `.*`
and `..key`; filters are not supported.

## Secrets never reach the model

- The agent can only run **saved requests**. It cannot send an arbitrary URL
  with a header of its choosing; auth (bearer, basic, API key, OAuth 2.0,
  SigV4, ...) is applied inside Rigel.
- Every string returned goes through a masker holding: all `secret` variables
  (including `RIGEL_SECRET_*` values), literal credentials in auth config,
  and every credential-like value that ended up on the wire (sensitive headers
  such as `Authorization`/`Cookie`/`X-Api-Key`, added query parameters, OAuth
  tokens obtained at run time). Raw, JSON-escaped (`\"`, `\/`, `\uXXXX`) and
  percent-encoded (`%2f`, `+`) forms are masked, ASCII case-insensitively. A pattern layer also masks `Bearer <token>`-shaped text.
- Response bodies are masked **before** slicing, with same-length `*` so byte
  ranges stay valid and a secret cut by a range boundary cannot leak. This
  matters when an API echoes the credentials it received.
- `describe_request` and `list_requests` print `{{api_token}}`, and `[REDACTED]` for
  literal credentials (auth, secret-named params/path variables, URL passwords
  and query values, secret-named body fields). Cached response bodies are
  stored masked. Collection load errors never quote the file's content.
- Limits: secrets shorter than 4 characters are not masked; a server that
  returns a *transformed* secret (hash, reversed) is not detected.

## Guardrails: `agent-policy.toml`

Looked up in `<collection>/.rigel/agent-policy.toml` and
`~/.config/rigel/agent-policy.toml`. Files combine restrictively (every
allow-list must allow; denials, confirmations union; smallest limits win).
The files are re-read on every call. An invalid file **fails closed** (every
call is refused with the parse error).

```toml
allowed_hosts = ["api.example.com", "*.internal.dev"]  # globs; empty = any
max_response_bytes = 16384        # cap on content returned by get_response
rate_limit_per_minute = 60        # across all agent requests

[denied_methods]                   # per environment name; "*" = every environment
prod = ["DELETE", "PUT", "PATCH", "POST"]

[[confirm]]                        # needs a human: MCP elicitation
envs = ["staging"]
methods = ["POST", "DELETE"]
hosts = ["*.example.com"]
```

- Checks run on the **fully resolved** request (after variables and `vars`
  overrides), before any network use, so `vars: {base_url: "https://evil"}`
  cannot bypass `allowed_hosts`.
- `confirm` uses elicitation when the client supports it, and **refuses** when
  it does not (or when the human declines).
- `run_collection` checks every request it would send up front (URL,
  scheme-less URLs and templated methods included), then runs it **with its
  scripts**. The engine calls a policy hook before every network send: the
  request itself (after any script edits to host, method or variables), each
  redirect hop and every `pm.sendRequest`. A refused send fails with a clear
  message, nothing reaches the network, and the denial is listed in
  `policy_denials` and the audit log. Credential headers are dropped when a
  redirect changes origin. A script's send that needs a `confirm` the human
  did not approve for the run is refused.
- Secrets that scripts put into variables marked secret, and every credential
  header actually sent, are registered with the masker for that run.
- `run_request` follows redirects itself: every hop is checked against the
  policy (an off-list `Location` is refused, nothing is sent), and credential
  headers are dropped when a hop changes origin.
- Agent `vars` are **literal** values (`{{...}}` in them is refused), cannot
  override variables used by the auth configuration (e.g. an OAuth token
  URL), and cannot move a request to a different host or downgrade https to
  http unless an `allowed_hosts` policy lists the new host. Without any
  policy this protects saved credentials but nothing else: the permissive
  default trusts the agent with saved requests.
- `allowed_hosts` entries may pin scheme and port: `https://api.example.com`,
  `api.example.com:8443`. A bare host matches any scheme and port. OAuth 2.0
  token/authorization endpoints are checked like request hosts.
- `denied_methods` is keyed on the environment name, which the agent chooses;
  use `[denied_methods_by_host]` (`"*.prod.example.com" = ["DELETE"]`) for
  rules that must hold.
- `rate_limit_per_minute` is shared by all sessions of one server process
  and counts requests, not requests sent by scripts.
- Every tool result is capped (about 64 KB, or the policy's
  `max_response_bytes` plus a small envelope); larger results are replaced by
  a truncation notice. Agent `timeout` is clamped to 120 s.
- The default (no files) is permissive, but responses carry an `advisory`
  when a mutating method hits an environment called `prod`/`production`/`live`,
  naming the rule that would have blocked it.

## Observability

Every tool call is appended to `agent-history.jsonl` in the Rigel app-data
directory (macOS: `~/Library/Application Support/dev.rigel.Rigel/`):

```json
{"ts_ms":1764700000000,"client":"claude-code","client_version":"1.4.0","session":"9f2c1a7e5b3d4c08a1e6f7d2b4c9a0e3","label":"Claude Code","tool":"run_request","request":"items/list.req.toml","env":"dev","status":200,"duration_ms":41,"bytes_returned":611,"decision":"allow"}
```

`client` and `client_version` are recorded from the MCP `initialize` handshake (`clientInfo`); `session` is a random id Rigel generates for each connection, so two sessions of the same client are told apart. These come from the client program, not from the model, but they are still not authenticated: any client can claim any name. `label` is the optional display name the client reported (`clientInfo.title`); it is self-reported, shown for convenience only, and never used to filter or decide anything. `history` returns only the calling session's entries unless `all_agents` is true. `decision` is `allow`,
`deny: <reason>` or `confirm: approved|declined|unavailable`. The file never
contains secrets (tool output is masked before it is measured and logged). It is created mode 0600 and rotated to `.1` at 10 MB.

## Benchmark

`cargo test -p rigel-mcp --test benchmark -- --nocapture` runs five scripted
tasks against local fixture servers. "Bytes" is everything that enters the
model's context: the command or tool call it writes plus the output it reads
(`curl -si URL` prints status line, headers and body). Tokens are bytes / 4.

| Task | curl -i bytes | curl tokens | Rigel bytes | Rigel tokens | Saved | Secret in context (curl / Rigel) |
|---|---:|---:|---:|---:|---:|---|
| 1. Find one field in a 2 MB JSON list | 2,262,244 | 565,561 | 611 | 153 | 100.0% | no / no |
| 2. Walk a 5-page paginated API | 55,193 | 13,799 | 2,279 | 570 | 95.9% | no / no |
| 3. Authenticated call, small JSON | 335 | 84 | 407 | 102 | -21.5% | yes / no |
| 4. Find one passage in a 150 KB HTML page | 181,113 | 45,279 | 813 | 204 | 99.6% | no / no |
| 5. Debug a 500 error (small body) | 347 | 87 | 458 | 115 | -32.0% | no / no |

One-time cost: the eight tool definitions are 4,764 bytes (~1,200 tokens) in
the agent's context for the session.

Reading it honestly:

- **Large responses are where it pays**: 96-100% fewer bytes, because the
  agent never sees the body, only its shape and the slice it asks for.
- **Small responses cost slightly more** (tasks 3 and 5: +20-30%) because the
  result is JSON with extra fields (`response_id`, `time_ms`, ...), and the
  tool-call envelope is larger than a short `curl` line. On a handful of tiny
  calls the ~1,200-token tool definitions are never recovered.
- The baseline is raw `curl -i`, as specified. A careful agent could pipe to
  `jq` or `head`, but it must first learn the shape (a probe of the same body)
  and then call again; Rigel's shape summary is that probe, capped at 1 KB.
- The secret column is the other claim: in task 3 the token is typed in the
  agent's `curl` command (and so sits in its context and transcripts); with
  Rigel it is never present in anything the model sees (asserted in
  `tests/mcp.rs`, which also feeds hostile servers that echo credentials).
- Success rate was not measured here (the scripted tasks are deterministic);
  that needs a live-model harness.

## Workspace trust

`rigel mcp` runs every collection **restricted** unless its root (or an
ancestor) is passed with `--trust <dir>` (repeatable; `McpConfig::trusted_roots`
for library users). The trust store used by `rigel trust` is not consulted, so
an agent host decides explicitly. Restricted means: no pre-request, test or
hook scripts run (`run_collection` reports `incomplete: true` and a
`workspace not trusted` warning), request-level proxy, CA, client-certificate
and `verify_tls = false` settings are ignored, and file body parts and binary
bodies are refused in `run_request` and `run_collection`.

## Not done / limits

- Authoring writes items and folders only; connections and environment variables are the
  user's to add. `create_cross_test` generates Python scripts only.

- `run_request` does not execute pre-request or test scripts (it says so in a
  `note`); use `run_collection` for scripted flows.
- Interactive OAuth flows (browser, device code) are disabled for agents.
- `get_response` handles live in memory per server process (512 kept); bodies
  live in the on-disk response cache and may be evicted.
