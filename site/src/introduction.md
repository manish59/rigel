# Welcome to Rigel

**Rigel is one tool for testing a full-stack app from end to end.** It is a fast, native
desktop app plus a `rigel` command line, open source under Apache-2.0, with no account, no
telemetry and no paid edition. (The desktop app's only automatic network call is a daily update
check, which you can turn off.)

![The Rigel window with a project open: the project tree on the left, a request in the middle, and the response with its test results below](images/main-window.png)

A response code says little about whether a feature works. Did the row land in the database?
Did the event reach Kafka? Did the app send the verification email? Rigel checks all of these
in **one flow**, from the same files, in the app or in CI.

> **Beta.** The latest published release is 0.9.0-beta.5. It works and is tested, but expect rough edges
> and some breaking changes before 1.0. [Report a problem](https://github.com/manish59/rigel/issues).

## What you can do with it

| You want to | Rigel gives you |
|---|---|
| Call an API and check the answer | HTTP, GraphQL, gRPC, WebSocket and more, with `rigel.test` assertions |
| Check what the app stored | Read-only database queries: Postgres, MySQL, SQL Server, SQLite, MongoDB, Redis, DynamoDB |
| Check what the app published | Wait for a Kafka, RabbitMQ, NATS, MQTT or Redis message |
| See what the app **sends out** | A local **mailbox** (SMTP capture), **SMS** and push capture, and a webhook catcher |
| Fake the outside world | Mock servers, a fake Google/Microsoft/GitHub login, host aliases |
| Check files, logs and traces | S3-compatible storage, Loki and Elasticsearch logs, Jaeger and Tempo traces |
| Run it all in CI | `rigel run` with JUnit and HTML reports and exit codes |
| Check speed | Load tests with latency percentiles and thresholds |

Everything is plain text files in a folder you keep in git. See [How the pieces fit](concepts/overview.md).

## Where to start

- New here? [Install Rigel](getting-started/install.md), then send
  [your first request](getting-started/first-request.md).
- Want the big picture? Read [How the pieces fit](concepts/overview.md): project, collection,
  environment, connection.
- Testing a real app? Follow the [worked example](guides/signup-example.md) where a sign-up
  sends a code by email and the test reads it, or the
  [ShopKit walkthrough](connecting/shopkit.md).

## Install in one line

macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex
```

Or with Homebrew (macOS and Linux): `brew install manish59/tap/rigel`.

Or download a package (`.msi`, `.dmg`, `.deb`, `.rpm`, `.AppImage`) from the
[GitHub Releases page](https://github.com/manish59/rigel/releases).

> **Windows SmartScreen.** Beta builds are not code-signed yet. If you installed an `.msi` by
> hand, Windows shows "Windows protected your PC". Click **More info**, then **Run anyway**.
> The one-line installer does not trigger this prompt.

More detail: [Install](getting-started/install.md).

## Source and help

- Source code: <https://github.com/manish59/rigel>
- Problems and ideas: <https://github.com/manish59/rigel/issues>
- Security reports: see [Security model](reference/security.md)
