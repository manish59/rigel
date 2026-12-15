# Governance policies

A policy is a TOML file that limits what Rigel may send, where it may run and
what it may export. The same rules (the `rigel-policy` crate) are enforced by the
CLI, the MCP server, private runners and the team server. Policies only ever
restrict: there is no way to loosen a rule from a lower level.

```sh
rigel policy check policy.toml                    # validate a file
rigel policy explain ./shop --env prod            # what would be blocked
rigel run ./shop -e prod --policy policy.toml     # enforce it
RIGEL_POLICY=/etc/rigel/org.toml rigel run ./shop # same, from the environment
```

## File format

```toml
version = 1                  # required; this build understands 1
name = "acme baseline"       # optional

[execution]                  # where runs may happen (globs)
allow = ["local", "runner:ci-*"]

[plugins]                    # plugin ids (globs)
allow = ["acme.*"]
deny  = ["acme.unsafe"]

[discovery]
collection_policy = true     # may a collection's own .rigel/policy.toml apply?

[[rule]]
id = "prod-read-only"        # shown in every decision and audit entry
envs = ["prod*"]             # scope: environment names (globs)
read_only = true             # effect
```

Unknown keys are errors, so a typo cannot silently weaken a policy.

### Rules

A `[[rule]]` has an `id`, optional **scope** fields that select the requests it
applies to, and at least one **effect**. A rule applies when every scope field
that is set matches; empty scope fields match everything.

| Scope | Meaning |
|---|---|
| `envs` | Environment name globs, case-insensitive. A request with no environment matches only `*`. |
| `collections` | Collection name globs. |
| `hosts` | Host patterns (below). If the host cannot be determined the rule applies (fail closed). |
| `methods` | HTTP methods. |

| Effect | Meaning |
|---|---|
| `allow_hosts = [..]` | Only these host patterns may be called. |
| `allow_cidrs = [..]` | Only these IP ranges may be called (union with `allow_hosts`). |
| `deny_hosts = [..]`, `deny_cidrs = [..]` | These may not be called. |
| `no_private_networks = true` | Refuse loopback, RFC 1918, link-local (cloud metadata), CGNAT, unique-local IPv6, IPv4-mapped IPv6 of those, `localhost`, `*.local`, `*.internal` and single-label names. |
| `allow_methods = [..]`, `deny_methods = [..]` | Allowed or refused methods. |
| `read_only = true` | Shorthand for `allow_methods = ["GET", "HEAD", "OPTIONS"]`. |
| `require_tls = true` | Only `https`/`wss`. |
| `max_timeout_ms`, `max_response_bytes` | Ceilings. The CLI clamps its default timeout and response cap to them, and refuses requests whose own timeout is higher. |
| `forbid_insecure_tls = true` | Refuse `verify_tls = false`, and every connection that skips certificate checks: `--insecure` / `-k` on `rigel grpc`, `ws`, `sse`, `mqtt`, `amqp`, `nats`, `redis` and `kafka`; saved WebSocket, Socket.IO, SSE, GraphQL-subscription and gRPC items with `insecure = true` (in `rigel run`, the desktop and MCP `run_protocol`); the desktop windows' insecure option; Redis `rediss://…#insecure` addresses; SMTP connections with TLS (`security` tls or starttls) and `insecure = true`; Kafka profiles with TLS on and `tls.insecure_skip_verify`, or a TLS-weakening property; and database connections with `tls.verify = "none"` (or `"ca"` on Postgres and MySQL, which skips the host name). Not covered: TLS settings inside a database connection string (`sslmode`, `ssl-mode`, `TrustServerCertificate`, `tlsInsecure`), and Postgres or MySQL with no `[tls]` table, whose driver default uses TLS without checking the certificate (RIGEL-AUDIT-102). MCP `run`, `run_request`, `run_collection` and `test_connection` apply the agent policy, not the governance policy (RIGEL-AUDIT-101). |
| `forbid_request_proxy = true` | Refuse requests (or collections) that set their own proxy. |
| `forbid_secret_export = true` | Secrets may not be exported or printed (`evaluate_export`). |
| `confirm = true` | Matching sends need a human's confirmation. |
| `require_auth = true` | Matching requests must have authentication (own or inherited). |
| `require_openapi_validation`, `require_breaking_change_gate` | Obligations: recorded here, enforced by the lanes that run those checks (`Policy::obligations`). |

OAuth 2.0 token requests (token, refresh and device endpoints) are checked too, before the
client secret is sent: host, address and TLS rules apply to them; method rules such as
`read_only` do not, because a token request is not a write to the API. The audit log shows
them as `POST (OAUTH TOKEN)`. A GraphQL schema fetch (introspection) is checked the same way
and shows as `POST (GRAPHQL INTROSPECTION)`.

Opening a database or message-broker connection is checked the same way, before the stored
password is used: each host the connection reaches (`host`/`port`, `url`, `brokers`, an `[ssh]`
tunnel host) is checked as `tcp://host:port/` against host and address rules, not method
rules. The audit log shows it as `CONNECT`. Hosts are checked as the connection file names
them, before an environment's `[hosts]` aliases are applied. Connection strings are read the
way the drivers read them: every host of a multi-host URL, a PostgreSQL query `host=` /
`hostaddr=` / `port=`, an ADO.NET `Server=`, and for PostgreSQL, MySQL and SQL Server the host
and port the driver will dial. A string with no readable host is checked as a placeholder
host under `.invalid`, so it is refused wherever `allow_hosts` restricts hosts.
When a rule sets `no_private_networks` or `deny_cidrs`, the addresses the connection will
dial are checked as well: after `[hosts]` aliases, with each host name resolved (a literal
IP as it is). An alias or a DNS answer that points at a refused address is refused, and a
name that cannot be resolved is refused too. Without such a rule nothing extra is looked up.
Through an SSH tunnel only the tunnel host is resolved here; the database behind it is
reached by the tunnel host. This applies to `rigel run`, `rigel test`, scripts, MCP
`run_protocol` and the desktop app's Database, Kafka, messaging, gRPC and realtime
(WebSocket, Socket.IO, SSE, GraphQL-WS) windows and connection Test, which load the
governance policy, and to the CLI's direct connection commands
(`rigel mqtt`, `amqp`, `nats`, `kafka`, `redis`, `sqs`, `sns`, `pubsub`, `servicebus`, `db`,
`grpc`, `ws` and `sse`; see [cli.md](cli.md#direct-connection-commands-and-the-policy)), which
load it the same way and check the hosts their client dials before connecting; other MCP tools follow the agent policy,
which has no address rules. Brokers and databases are judged as `tcp://host:port/`; gRPC,
WebSocket, Socket.IO, SSE and GraphQL-WS are judged with their URL's own scheme
(`ws`/`wss`, `http`/`https`; a bare gRPC `host:port` as `https`, or `http` with plaintext),
as `rigel run` judges those items, so `require_tls` and scheme-pinned host patterns apply.
These windows and commands apply no `[hosts]` aliases or proxy, so the address rules judge
that host, resolved. A `mongodb+srv://` string is checked by its SRV name's ordinary
address; most SRV names have none, so under these rules use the standard `mongodb://` string
with the members' hosts. Hosts a cluster announces later (Kafka brokers, replica-set
members, Redis Cluster nodes) are not checked, and the driver resolves the name again when
it dials.

Host patterns are `[scheme://]host-glob[:port]`: `api.example.com`, `*.example.com`
(`*` matches any run of characters, dots included), `https://api.example.com`
(pins `https` and port 443), `dev.local:8080`, `10.0.0.5`, `[::1]:8080`.
Internationalized names match in Unicode or punycode form (`bücher.example` equals
`xn--bcher-kva.example`). IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1`) are treated
as the IPv4 address, and `http://2130706433/` is the loopback address because URLs are
normalized before matching. CIDR ranges go in `*_cidrs`, e.g. `10.0.0.0/8`, `fd00::/8`.

Limits of host matching: host rules (`allow_hosts`, `deny_hosts`, `allow_cidrs`) look at the
name, not at DNS answers. `no_private_networks` and `deny_cidrs` also judge the resolved
addresses (HTTP at connect time; database and broker connections just before the driver
connects). For connections the driver resolves the name again when it dials, so a DNS answer
that changes in between (DNS rebinding) is not seen; `[hosts]` aliases and literal IPs cannot
change that way. Hosts a broker or cluster announces later (Kafka brokers, MongoDB replica
set members, Redis Cluster nodes) are not checked. Combine these rules with `allow_hosts` for
names you control.

## Levels and merging

Policies come from four levels, highest first: **org > team > workspace > local**.
Merging concatenates the rules and intersects the list settings (`[execution]`,
`[plugins]`), so the merged policy is never more permissive than any input. A deny
at a higher level cannot be undone below, there is no "allow" override, and the
order files are merged in does not change any decision (both properties are tested
with randomized rule combinations). `collection_policy = false` anywhere wins.

Rule ids in decisions carry their level: `org/prod-read-only`.

The CLI treats every file from `--policy` / `RIGEL_POLICY` (a `PATH`-style list) as
org-level. The collection's own `.rigel/policy.toml` is local-level and is read only
when trusted: `--trust-policy-files`, `RIGEL_TRUST_POLICY_FILES=1`, or an explicit
policy with `[discovery] collection_policy = true`. An explicit
`collection_policy = false` forbids it regardless. Because local policy can only
restrict, trusting it can make a run stricter but never looser.

## Decisions

`Policy::evaluate_send`, `evaluate_run`, `evaluate_export` and `evaluate_plugin`
return `Allow`, `Deny(reason)` or `Confirm(reason)`. A reason names the rule and has
a deterministic message: `method POST is not allowed in environment "prod" (allowed: GET, HEAD, OPTIONS) [rule org/prod-read-only]`.
Deny beats confirm. `PolicyGuard` adapts a policy to the engine's `SendGuard`; the
engine calls it before every send and before every redirect hop, so a redirect to
a denied host is stopped before the request leaves, and each decision is recorded
(URLs without credentials or query).

`rigel run` first evaluates the whole run (`evaluate_run`): location, then every
request's method, TLS flag, timeout, proxy and authentication, with `{{variables}}`
resolved from the environment and `--env-var` (secret
variables are never substituted). Host checks for URLs that still contain unresolved
variables are left to the per-send guard. If anything is denied, nothing is sent and
the exit code is 4 (`--json` carries the rule ids in `error.message`). A send refused
later by the guard fails that request and the run exits 1. `--policy-approve` answers
yes to `confirm` rules.

## Examples

Production is read-only, and writes anywhere need a confirmation:

```toml
version = 1

[[rule]]
id = "prod-read-only"
envs = ["prod", "production*"]
read_only = true

[[rule]]
id = "confirm-writes"
methods = ["POST", "PUT", "PATCH", "DELETE"]
confirm = true
```

No private networks (blocks SSRF-style access to internal services and cloud metadata):

```toml
version = 1

[[rule]]
id = "no-private-networks"
no_private_networks = true
```

TLS required, no insecure TLS, no per-request proxies, and a ceiling on time and size:

```toml
version = 1

[[rule]]
id = "tls-only"
require_tls = true
forbid_insecure_tls = true
forbid_request_proxy = true
max_timeout_ms = 30000
max_response_bytes = 52428800
```

Host allow-list for one collection, with a method limit on a host:

```toml
version = 1

[[rule]]
id = "payments-hosts"
collections = ["payments"]
allow_hosts = ["*.payments.example.com", "https://auth.example.com"]

[[rule]]
id = "ledger-read-only"
hosts = ["ledger.payments.example.com"]
read_only = true
```

Only run in CI runners, secrets never leave the machine, required checks:

```toml
version = 1

[execution]
allow = ["runner:ci-*"]

[[rule]]
id = "secrets-stay-put"
forbid_secret_export = true

[[rule]]
id = "api-quality-gates"
envs = ["staging", "prod*"]
require_openapi_validation = true
require_breaking_change_gate = true
```

## MCP

`rigel mcp` keeps its `agent-policy.toml` format (`allowed_hosts`,
`denied_methods`, `denied_methods_by_host`, `[[confirm]]`, `max_response_bytes`,
`rate_limit_per_minute`). Each file is translated into local-level `rigel-policy`
rules and every decision is made there, so denials carry rule ids such as
`local/f0.denied_methods.0`. An allow-list entry that is not a valid host pattern
makes the file invalid, and tool calls that need the policy are refused (it fails closed).
