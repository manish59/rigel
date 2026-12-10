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

Keys are host names (case-insensitive) or `*.suffix`; values are IP addresses (a wrong value
is a parse error naming the file).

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
with two buttons: **Map kafka to 127.0.0.1 for this environment** (adds the entry to the
active environment file, keeping its comments, and connects again) and **Copy hosts line**
(`127.0.0.1 kafka`, for the system hosts file).

**Limit.** rdkafka 0.38 has no hook for address resolution (librdkafka's
`rd_kafka_conf_set_resolve_cb` is not exposed by the Rust crate and cannot be reached without
raw FFI), so an alias fixes the bootstrap list but a broker announcing `kafka:9092` is still
resolved by the operating system. For Kafka the reliable fixes are the broker's
`advertised.listeners` (a host listener such as `localhost:29092`) or the hosts-file line.
