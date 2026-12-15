# Host aliases per environment

A local test stack often announces names only its own Docker network knows (`kafka`,
`mongo2`). An environment can map such names to addresses **for Rigel's own connections**;
nothing is written to `/etc/hosts` or the Windows hosts file.

```toml
# environments/local.toml
name = "local"

[hosts]
kafka = "127.0.0.1"
"api.myapp.local" = "127.0.0.1"
"*.myapp.local" = "127.0.0.2"     # every name below myapp.local; an exact name wins
```

Keys are host names (case-insensitive) or `*.suffix`, never IP addresses (a key whose last
label is a number, like `10.0.0.5` or `127.1`, is refused); values are IP addresses (a wrong value
is a parse error naming the file). A key with a port (`kafka:9092`), a trailing dot, or two
keys that differ only by case is refused with a message naming the file.

**Trust.** Aliases decide where traffic (and the secrets in it) goes, so a workspace you have
not trusted has its `[hosts]` ignored, with a warning, like proxy and TLS overrides. In a
trusted one, an alias to an address that is not loopback (`127.x`, `::1`) is allowed but
flagged with a warning on the run. Copying an environment to a production one clears its
aliases.

**Personal aliases.** `environments/.local/<env>.toml` (git-ignored, see environments.md) may
carry its own `[hosts]`; its entries replace the shared ones by name. The Kafka window's
**Map** button writes there, never to the shared committed file.

**Limit.** Aliases are set on the shared HTTP client per run (each alias set has its own
pool), so two runs with different environments sharing one client at the same moment would
overwrite each other's aliases; the app and CLI run one environment at a time.

**Proxies.** Aliases do not apply to requests sent through an HTTP proxy: the proxy resolves
the name, not Rigel.

**One pool per alias set.** Each distinct set of aliases gets its own HTTP client and
connection pool, so switching environments never reuses a connection made under other aliases.

## Where it applies

| Connection | Effect |
|---|---|
| HTTP requests, runs, sends | The name connects to the mapped address. The URL, the `Host` header and the TLS server name (SNI and certificate check) keep the original name. |
| Kafka | The `bootstrap.servers` list is rewritten. **Not** the addresses brokers announce in metadata (see below). |
| MongoDB | A connection whose host is aliased connects to the IP with `directConnection=true`, so the driver does not follow replica-set member names. |
| Redis (`redis://`) and Sentinel | The server host is mapped; a Sentinel-announced master name is mapped too. Not applied to `rediss://` (the host name is the certificate name). |
| AMQP, MQTT, NATS (no TLS) | The address host is mapped. |

TLS connections to databases and queues keep their host name unchanged.

## Names a service announces that this computer cannot find

Kafka brokers, MongoDB replica-set members and Redis cluster nodes tell the client their own
addresses. When one does not resolve, Rigel reports (plain words, with the host name):

> The broker says it is at kafka:9092, which this computer can't find.

(`replica set member` and `cluster node` for the others.) The Kafka window shows this line
with **Copy hosts line** (`127.0.0.1 kafka`, for the system hosts file) and, only when the
name is one in the bootstrap servers you typed, **Map kafka to 127.0.0.1 for this
environment** (adds it to your personal overlay and connects again). A name the brokers
announce (not in your bootstrap list) cannot be fixed by an alias: the window says to set
`advertised.listeners` on the broker to an address clients can reach.

**Limit.** rdkafka 0.38 has no hook for address resolution (librdkafka's
`rd_kafka_conf_set_resolve_cb` is not exposed by the Rust crate and cannot be reached without
raw FFI), so an alias fixes the bootstrap list but a broker announcing `kafka:9092` is still
resolved by the operating system. For Kafka the reliable fixes are the broker's
`advertised.listeners` (a host listener such as `localhost:29092`) or the hosts-file line.
