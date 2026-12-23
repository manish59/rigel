# Rigel

**Test your whole backend in one run: API, database, Kafka, email.**

Rigel is a fast, native, open-source desktop app and CLI for end-to-end testing. One test calls
your API, checks the row it wrote, and waits for the event it published. That covers HTTP,
GraphQL, gRPC, WebSocket, databases, Kafka, Redis and other brokers, storage, logs and traces.
AI assistants can write and run the tests too, through the built-in MCP server.

No login, no telemetry, no Electron, no paid edition. Apache-2.0.

<p align="center">
  <img src="docs/media/agent-demo.gif" alt="An AI assistant uses rigel mcp to build and run one test across an API, a database and a Kafka topic" width="100%">
  <br><sub>An AI assistant builds and runs one API → database → Kafka test through <code>rigel mcp</code> (a scripted demo).</sub>
</p>

[![Latest release](https://img.shields.io/github/v/release/manish59/rigel?include_prereleases&label=release)](https://github.com/manish59/rigel/releases)
[![CI](https://github.com/manish59/rigel/actions/workflows/ci.yml/badge.svg)](https://github.com/manish59/rigel/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![MSRV 1.97](https://img.shields.io/badge/rust-1.97%2B-orange.svg)](Cargo.toml)

<p align="center">
  <img src="docs/desktop-dark.png" alt="Rigel desktop app, dark theme" width="49%">
  <img src="docs/desktop-light.png" alt="Rigel desktop app, light theme" width="49%">
</p>

**Install in one line** (no Rust, no admin; more options in [Install](#install)):

```sh
# macOS and Linux
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex
```

## One test, the whole stack

Create an order through the API, then check that the database has it and that the app
announced it on Kafka:

```js
// pre-request: start listening before the request is sent
rigel.messages.listen("kafka:order-events");

// tests: run after POST /orders returns
rigel.test("order is created", () => rigel.response.to.have.status(201));
const id = rigel.response.json().id;

const row = await rigel.db.one("orders-db", "SELECT status FROM orders WHERE id = $1", [id]);
rigel.expect(row.status).to.equal("pending");                    // the row was written

await rigel.messages.waitFor({                                    // the event was published
  source: "kafka:order-events",
  match: { json: { path: "$.order_id", value: id } },
});
```

Database connections are read-only by default, and production connections stay read-only.
The same test runs in the desktop app, in CI with `rigel run`, and from an AI assistant
through `rigel mcp`.

> **Status: release candidate.** The latest published release is
> [1.0.0-rc.1](https://github.com/manish59/rigel/releases/tag/v1.0.0-rc.1)
> ([release notes](docs/release/1.0.0-rc.1.md)), the first candidate for 1.0.
> The desktop app, CLI, importers and protocol clients work
> and are tested (4,200+ tests on Windows, macOS and Linux, plus click-through UI tests). Only fixes go in before 1.0;
> please [report problems](https://github.com/manish59/rigel/issues)
> (the command palette's "Report a problem…" attaches a redacted log).

## Why Rigel

| | Rigel |
|---|---|
| **Fast** | Native GPU UI ([gpui](https://www.gpui.rs/)), no Electron. The current build has not been re-measured; the latest scale run (2026-12-03, on a machine under heavy load), its method and its budgets are in [docs/perf/budgets.md](docs/perf/budgets.md). |
| **Git-native** | A collection is a folder of readable TOML files, one per request. Review changes in pull requests, merge them like code. |
| **Postman-compatible** | Imports Postman collections and environments; runs most `pm.*` scripts (`pm` is the same object as Rigel's own `rigel`; with `pm.sendRequest`, `require('lodash')`, chai, ajv…). Some Postman APIs differ or are missing: see [differences from Postman](docs/file-format.md#differences-from-postman). |
| **Secret-safe** | Variables marked `secret = true` never go into project files or git: their values are kept on disk in an encrypted per-project vault in your user data folder (key in the OS keychain, sealed with DPAPI on Windows, or a 0600 key file on Linux without a keychain), and masked in reports, the GUI and agent output. |
| **For AI agents** | `rigel mcp` lets agents call your APIs: auth is applied inside Rigel, known secret values are masked in results (best effort, not a confidentiality boundary), and data-changing calls ask you first unless you pass `--allow-agent-writes`. Large responses come back as a shape summary plus the slice the agent asks for. What it does and does not protect, and how the token numbers were measured: [docs/ai.md](docs/ai.md). |

## What you can test

| Kind of test | How Rigel does it |
|---|---|
| **API** (REST, GraphQL, SOAP) | Requests with assertions in `rigel.test` scripts; Preview shows the exact request before it is sent. |
| **End-to-end flows** | Chain requests, pass values between steps, check the database, the message that was published and the log line that was written, in one run. |
| **Database checks** | Postgres, MySQL, SQL Server, SQLite, MongoDB, Redis, DynamoDB: read-only by default, bound parameters, results in tests (`rigel.db`). |
| **Messaging** | Kafka produce/consume, RabbitMQ, NATS, MQTT, Redis pub/sub, cloud queues: publish and wait for the message (`rigel.messages`). |
| **Realtime and RPC** | WebSocket, Server-Sent Events, Socket.IO, GraphQL subscriptions, gRPC (all streaming modes). |
| **Storage, logs, traces** | S3-compatible storage (`rigel.storage`), Loki logs (`rigel.logs`), Jaeger/OTLP traces (`rigel.traces`). |
| **Contract** | Import OpenAPI and check responses against the spec. |
| **Regression and CI** | `rigel run` with data files, JUnit/JSON reports, CI-friendly exit codes, flaky-test detection. |
| **Load** | The same requests under concurrent workers, with latency percentiles. |
| **Mocks** | A local mock server from saved examples. |

Browser UI testing is out of scope: Rigel tests what your app sends and stores, not its pixels.

Start from a [template](docs/templates.md) for each kind: `rigel new my-tests --template crud-flow` (`--list-templates` lists them).

## Features

- **HTTP:** every method, params, headers, all body modes (JSON, raw, form-data with files,
  urlencoded, binary, GraphQL), cookies, redirects, proxies (HTTP/HTTPS/SOCKS5), custom CAs,
  mTLS (PEM and PKCS#12), HTTP/2, and DNS/TCP/TLS/TTFB timing.
- **Auth:** Basic, Bearer, API key, Digest, OAuth 1.0 (HMAC/RSA), OAuth 2.0 (all grants,
  PKCE, device code, refresh), JWT (HS/RS/PS/ES), AWS SigV4, NTLM, Hawk, Akamai EdgeGrid, ASAP.
- **Scripting:** pre-request and test scripts in a sandboxed QuickJS runtime with the `rigel.*` API (`pm.*`, the same object, for Postman scripts).
- **Runner:** iterations, CSV/JSON data files, folders, bail, JUnit/JSON reports, CI-friendly exit codes.
- **Import:** Postman v2.0/v2.1 and environments, OpenAPI 3.x / Swagger 2.0, HAR, Insomnia, Bruno, cURL.
- **Export:** Postman v2.1 (a collection imported from Postman exports and re-imports unchanged; Rigel-only parts such as Python scripts, per-request timeouts and environments are left out, with a warning; a Postman collection's variables become environment values on import and are not exported back), HAR.
- **Code generation:** 22 targets (cURL, Python, JavaScript, Go, Rust, Java, Kotlin, C#, PHP, Ruby, Swift, Dart, PowerShell…).
- **Protocols:** gRPC (reflection or `.proto`, all streaming modes), WebSocket, Server-Sent Events,
  Socket.IO, GraphQL subscriptions, Kafka (consume/produce, consumer-group lag, Schema Registry
  with Avro/Protobuf/JSON Schema).
- **Git:** clone collections from GitHub, pull with request-level change summaries, push.

## Install

**1. One line** (prebuilt from the latest GitHub release, no Rust, no admin):

```sh
# macOS and Linux
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex
```

This installs the desktop app and the `rigel` CLI for your user: `~/Applications/Rigel.app` and
`~/.local/bin/rigel` on macOS; `~/.local/bin` plus an app-menu entry on Linux;
`%LOCALAPPDATA%\Programs\Rigel` plus a Start menu entry and your `PATH` on Windows. Every
download is checked against the release's `SHA256SUMS` first (a mismatch stops the install).
Files fetched by the script are not quarantined, so the unsigned beta opens without a
Gatekeeper or SmartScreen prompt. Options: `sh -s -- --version 1.0.0-rc.1`,
`--channel beta`, `--cli-only`, `--uninstall` (PowerShell: `-Version`, `-Channel`, `-CliOnly`,
`-Uninstall`; or `RIGEL_VERSION` / `RIGEL_CHANNEL`). Details for Windows:
[docs/install-windows.md](docs/install-windows.md).

**2. Homebrew** (macOS and Linux): `brew install manish59/tap/rigel` installs the `rigel`
command and MCP server; `brew install --cask manish59/tap/rigel-desktop` the desktop app
(macOS; until it is notarized, the first start asks once as below). Homebrew installs never
self-update: run `brew upgrade`.

**3. Download a package** from the [releases page](https://github.com/manish59/rigel/releases):
`.msi` (Windows), `.dmg` (macOS), `.deb`, `.rpm`, `.AppImage` (Linux). Beta builds are not yet
signed, so the first start asks once: Windows SmartScreen "Windows protected your PC" → **More
info** → **Run anyway**; macOS 15 → **System Settings → Privacy & Security → Open Anyway**.

**Code signing policy:** Windows builds are signed through SignPath once the project is
approved: free code signing provided by [SignPath.io](https://about.signpath.io), certificate
by [SignPath Foundation](https://signpath.org). Who builds, reviews and approves, and what Rigel
sends over the network: [docs/code-signing-policy.md](docs/code-signing-policy.md).

**4. From source.** You need CMake (for the Kafka client); Rust 1.97+ is set up privately if
missing:

```sh
git clone https://github.com/manish59/rigel && cd rigel
./scripts/install.sh --from-source --deps        # macOS and Ubuntu/Debian
```

This builds with the `local` profile and installs like the prebuilt path. `--deps` installs
missing system packages (Homebrew `cmake` on macOS; the `apt` packages below on Linux, with
`sudo`). If your Rust is missing or too old, the script downloads a private toolchain into
`~/.local/share/rigel/rust` and leaves your own Rust setup unchanged; `--check` only checks
prerequisites. Update with `git pull && ./scripts/install.sh --from-source`; remove with
`./scripts/install.sh --uninstall`. On Windows:
`powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -FromSource` (needs Visual Studio
Build Tools, CMake, Perl and NASM; see [docs/install-windows.md](docs/install-windows.md)).

Linux packages the desktop app needs: `build-essential cmake pkg-config libssl-dev
libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-xcb-dev
libfontconfig-dev libasound2-dev libdbus-1-dev`. `scripts/linux-check.sh` runs clippy and the
tests in Docker.

## Platform support

| Platform | Status |
|---|---|
| macOS (Apple silicon, Intel) | Primary. Native menu bar, traffic-light title bar. |
| Linux (Wayland or X11) | Built and tested in CI. Needs a Vulkan-capable GPU driver (Mesa `vulkan-*`/proprietary) plus the libraries above at run time. Uses the window manager's title bar; if the compositor only offers client-side decorations, Rigel draws its own minimize/maximize/close. |
| Windows 10/11 (x64) | Release-blocking: the whole workspace (desktop and Kafka included) is linted and tested in CI on Windows, the desktop window is smoke-tested and the MSI is installed and uninstalled on every change. Rigel draws its own title bar and window buttons; per-monitor HiDPI and long paths are on. ARM64 runs the x64 build until a native one ships. See [docs/install-windows.md](docs/install-windows.md). |

**System requirements.** Windows 10 (1809+) or 11, x64; macOS 11+ (Apple silicon or Intel);
Linux x64 with Wayland or X11. 4 GB RAM. No dedicated graphics card is needed: on Windows Rigel
draws with DirectX and falls back to the built-in software renderer (WARP); on Linux it needs a
Vulkan driver (Mesa's `lavapipe` works without a GPU). If graphics cannot start, Rigel says so
and the CLI (`rigel`) still works.

Shortcuts use Cmd on macOS and Ctrl elsewhere. There is no native menu bar off macOS;
every command is in the command palette (Ctrl+K or Ctrl+Shift+P).

## Quick start

```sh
rigel new my-api                 # scaffold a project
rigel run my-api -e local        # run it
```

Then open the `my-api` folder in the desktop app. From a source checkout,
`cargo run -p rigel-desktop --release -- --demo` opens a built-in offline demo API.

```
Rigel · my-api · env: local

→ examples / Get with query
  GET https://httpbin.org/get?hello=world [200 OK, 284 B, 399 ms]
  ✓ status is 200
  ✓ echoes the query
```

## Learn

[Tutorials](docs/tutorials/README.md): short, hands-on guides with runnable examples against a
local mock, for both the desktop app and the CLI.
[Getting started](docs/tutorials/01-getting-started.md) ·
[Templates](docs/tutorials/02-templates.md) ·
[Fake data](docs/tutorials/03-fake-data.md) ·
[Scripts and tests](docs/tutorials/04-scripts-and-tests.md) ·
[Real services](docs/tutorials/05-end-to-end-services.md) ·
[Mock servers](docs/tutorials/06-mock-servers.md) ·
[Git](docs/tutorials/07-git.md) ·
[Import, export, proxy, load](docs/tutorials/08-import-export-load.md).
Reference: [testing guide](docs/testing-guide.md), [CLI](docs/cli.md),
[templating](docs/templating.md).

## CLI

```sh
rigel run <dir> [-e env] [--env-var K=V] [-d data.csv] [-n 3] [--folder Users] [--bail]
                [-r cli -r junit --report-junit out.xml] [-r json]
rigel record --out <folder> [--port 8888] [--host <glob>] [--max N] [--env local] [--force]
rigel validate [path]              # static check: TOML, variables, connections, literal secrets
rigel prove <folder>               # mutation-check that every test in a folder can fail
rigel import <file> <dir>          # Postman, OpenAPI, HAR, Insomnia, Bruno, cURL
rigel export <dir> --format postman|har|postman-env
rigel codegen <request.req.toml> -t python-requests
rigel clone owner/repo             # also: pull, status, push, repos
rigel grpc | ws | sse | kafka …    # protocol clients
rigel mcp <dir>                    # MCP server for AI agents
```

Exit codes: `0` all passed, `1` failures, `2` usage or load error.

## Collections are plain files

```
my-api/                      # the project
  rigel-project.toml         # name, id, selected environment
  environments/
    local.toml  prod.toml    # every variable lives in an environment
  connections/               # databases, messaging, storage, observability
  collections/my-api/
    rigel.toml               # name, auth, scripts
    users/
      folder.toml            # folder-level auth and scripts
      get-user.req.toml      # one request per file
```

## Scripts

```js
rigel.test("status is 200", () => rigel.response.to.have.status(200));
rigel.environment.set("token", rigel.response.json().token);
```

`rigel` and `pm` are the same object: `pm` is kept so most Postman scripts run as they are.
Some do not: values set with `pm.environment.set` and the like last for the run only, and
`pm.response.cookies` and form-mode `pm.request.body` are missing
([differences from Postman](docs/file-format.md#differences-from-postman)).
Scripts run sandboxed: no file, process or raw network access (only `rigel.sendRequest`),
a 64 MB memory cap and a 5 s timeout.

## Project layout

| Path | Purpose |
|---|---|
| `crates/rigel-model` | Data model and the on-disk TOML format |
| `crates/rigel-engine` | Variables, HTTP, auth schemes, networking, collection runner |
| `crates/rigel-script` | Sandboxed JavaScript and Python (`rigel.*`, alias `pm.*`) |
| `crates/rigel-import` | Importers and exporters |
| `crates/rigel-codegen` | Code snippet generation |
| `crates/rigel-grpc`, `rigel-realtime`, `rigel-stream` | gRPC; WebSocket/SSE/Socket.IO/GraphQL subscriptions; Kafka |
| `crates/rigel-mcp` | MCP server for AI agents |
| `crates/rigel-workspace`, `rigel-vcs` | Fast workspace index, sessions, response cache; Git and GitHub |
| `crates/rigel-app-core` | GUI-independent editor engine and view-model |
| `crates/rigel-server` | Team server: paused, not part of 1.0 and not in the release packages; do not deploy ([ADR 0019](docs/decisions/0019-git-native-team-mode.md)) |
| `crates/rigel-cli` | The `rigel` binary |
| `apps/rigel-desktop` | The desktop app (gpui) |

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first, and please follow
the [Code of Conduct](CODE_OF_CONDUCT.md). Report security issues privately as described in
[SECURITY.md](SECURITY.md), not in public issues.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for
third-party components. Unless you state otherwise, any contribution you submit for
inclusion in Rigel is licensed under Apache-2.0, without additional terms or conditions.
