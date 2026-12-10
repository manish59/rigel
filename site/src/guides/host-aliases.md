# Host aliases

A local test stack often announces names only its own Docker network knows (`kafka`, `mongo2`).
An environment can map such names to addresses **for Rigel's own connections**. Nothing is written
to `/etc/hosts` or the Windows hosts file: aliases apply only inside Rigel.

```toml
# environments/local.toml
name = "local"

[hosts]
kafka = "127.0.0.1"
"api.myapp.local" = "127.0.0.1"
"*.myapp.local" = "127.0.0.2"     # every name below myapp.local; an exact name wins
```

Keys are host names (case-insensitive) or `*.suffix`. Values are IP addresses. A wrong value is a
parse error that names the file.

## Where an alias applies

| Connection | Effect |
|---|---|
| HTTP requests and runs | The name connects to the mapped address. The URL, the `Host` header and the TLS name keep the original name |
| Kafka | The `bootstrap.servers` list is rewritten. Not the addresses the brokers announce |
| MongoDB | A connection to an aliased host uses the IP with `directConnection=true` |
| Redis (`redis://`) and Sentinel | The server host is mapped. Not applied to `rediss://` |
| AMQP, MQTT, NATS (no TLS) | The address host is mapped |

Aliases do not apply to requests sent through an HTTP proxy.

## Personal aliases

`environments/.local/<env>.toml` (git-ignored) may have its own `[hosts]`. Its entries replace the
shared ones by name. The Kafka window's **Map** button writes there, never to the shared file.

## Trust

Aliases decide where traffic (and the secrets in it) goes, so a project you have not trusted has
its `[hosts]` ignored, with a warning. In a trusted one, an alias to an address that is not
loopback is allowed but flagged. Copying an environment to a production one clears its aliases.

## A name your computer cannot find

Kafka brokers, MongoDB replica-set members and Redis cluster nodes tell the client their own
addresses. When one does not resolve, Rigel says so:

> The broker says it is at kafka:9092, which this computer can't find.

The Kafka window offers **Copy hosts line** (`127.0.0.1 kafka`, for the system hosts file) and,
when the name is in the bootstrap servers you typed, **Map kafka to 127.0.0.1 for this
environment**.

A limit: for Kafka, an alias fixes the bootstrap list, but a broker that announces `kafka:9092` is
still resolved by the operating system. The reliable fix is the broker's `advertised.listeners` (a
host listener such as `localhost:29092`), or the hosts-file line.
