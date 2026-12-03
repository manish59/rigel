# Rigel

**A fast, native, open-source API client.** Git-native collections, Postman-compatible
scripts, every auth scheme, gRPC, WebSocket, Kafka, an MCP server for AI agents, and a
self-hosted server for teams. No forced login, no telemetry, no Electron.

[![CI](https://github.com/manish59/rigel/actions/workflows/ci.yml/badge.svg)](https://github.com/manish59/rigel/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![MSRV 1.97](https://img.shields.io/badge/rust-1.97%2B-orange.svg)](Cargo.toml)

<p align="center">
  <img src="docs/desktop-dark.png" alt="Rigel desktop app, dark theme" width="49%">
  <img src="docs/desktop-light.png" alt="Rigel desktop app, light theme" width="49%">
</p>

> **Status: pre-alpha.** The engine, CLI, importers, protocol clients and MCP server work
> and are tested (600+ tests). The desktop app runs, but several request panels are
> still being built. Expect breaking changes before 1.0.
> See the [feature catalog](docs/features.toml) and [ARCHITECTURE.md](ARCHITECTURE.md).

## Why Rigel

| | Rigel |
|---|---|
| **Fast** | Native GPU UI ([gpui](https://www.gpui.rs/)): ~160 ms cold start, 200 tabs in ~100 MB, a 50 MB response opens in ~150 ms. |
| **Git-native** | A collection is a folder of readable TOML files, one per request. Review changes in pull requests, merge them like code. |
| **Postman-compatible** | Imports Postman collections and environments; runs `pm.*` scripts (with `pm.sendRequest`, `require('lodash')`, chai, ajv…). |
| **Secret-safe** | Secrets are marked `secret = true`, never written to disk, and masked in reports, the GUI and agent output. |
| **AI-native** | `rigel mcp` lets agents call your APIs with policy guardrails and secret masking, using up to 99% fewer tokens than raw `curl` on large responses ([docs/ai.md](docs/ai.md)). |
| **Self-hostable** | `rigel-server`: orgs, RBAC, OIDC SSO, API tokens and a tamper-evident audit log, on Postgres ([docs/server.md](docs/server.md)). |

## Features

- **HTTP:** every method, params, headers, all body modes (JSON, raw, form-data with files,
  urlencoded, binary, GraphQL), cookies, redirects, proxies (HTTP/HTTPS/SOCKS5), custom CAs,
  mTLS (PEM and PKCS#12), HTTP/2, and DNS/TCP/TLS/TTFB timing.
- **Auth:** Basic, Bearer, API key, Digest, OAuth 1.0 (HMAC/RSA), OAuth 2.0 (all grants,
  PKCE, device code, refresh), JWT (HS/RS/PS/ES), AWS SigV4, NTLM, Hawk, Akamai EdgeGrid, ASAP.
- **Scripting:** pre-request and test scripts in a sandboxed QuickJS runtime with Postman's `pm.*` API.
- **Runner:** iterations, CSV/JSON data files, folders, bail, JUnit/JSON reports, CI-friendly exit codes.
- **Import:** Postman v2.0/v2.1 and environments, OpenAPI 3.x / Swagger 2.0, HAR, Insomnia, Bruno, cURL.
- **Export:** Postman v2.1 (lossless round trip), HAR.
- **Code generation:** 22 targets (cURL, Python, JavaScript, Go, Rust, Java, Kotlin, C#, PHP, Ruby, Swift, Dart, PowerShell…).
- **Protocols:** gRPC (reflection or `.proto`, all streaming modes), WebSocket, Server-Sent Events,
  Socket.IO, GraphQL subscriptions, Kafka (consume/produce, consumer-group lag, Schema Registry
  with Avro/Protobuf/JSON Schema).
- **Git:** clone collections from GitHub, pull with request-level change summaries, push.

## Install

**macOS and Linux**, prebuilt from the latest GitHub release (no Rust needed):

```sh
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/get.sh | sh
```

This installs the desktop app (`~/Applications/Rigel.app` on macOS; an app-menu entry on
Linux) and the `rigel` CLI to `~/.local/bin`. Every download is checked against the release's
`SHA256SUMS` first. Options: `sh -s -- --version 0.9.0-beta.1`, `--cli-only`, `--uninstall`.
**Windows**: download the `.msi` from the [releases page](https://github.com/manish59/rigel/releases).
Beta builds are not yet signed: Windows SmartScreen shows "More info, Run anyway".

**From source.** You need [Rust](https://rustup.rs) 1.97 or newer and CMake (for the Kafka
client):

```sh
git clone https://github.com/manish59/rigel && cd rigel
./scripts/install.sh --deps        # macOS and Ubuntu/Debian
```

This builds a release, installs the `rigel` CLI to `~/.local/bin`, and installs the desktop app
(`~/Applications/Rigel.app` on macOS; an app-menu entry on Linux). `--deps` installs missing
system packages (Homebrew `cmake` on macOS; the `apt` packages below on Linux, with `sudo`).
If your Rust is missing or too old, the script downloads a private toolchain into
`~/.local/share/rigel/rust` and leaves your own Rust setup unchanged; `--check` only sets up and
checks prerequisites. Update with `git pull && ./scripts/install.sh`; remove with `./scripts/install.sh --uninstall`.
On Windows run `powershell -ExecutionPolicy Bypass -File scripts\install.ps1` (needs Visual
Studio Build Tools, CMake, Perl and NASM; not yet verified on real Windows hardware).

Linux packages the desktop app needs: `build-essential cmake pkg-config libssl-dev
libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-xcb-dev
libfontconfig-dev libasound2-dev libdbus-1-dev`. `scripts/linux-check.sh` runs clippy and the
tests in Docker.

## Platform support

| Platform | Status |
|---|---|
| macOS (Apple silicon, Intel) | Primary. Native menu bar, traffic-light title bar. |
| Linux (Wayland or X11) | Built and tested in CI. Needs a Vulkan-capable GPU driver (Mesa `vulkan-*`/proprietary) plus the libraries above at run time. Uses the window manager's title bar; if the compositor only offers client-side decorations, Rigel draws its own minimize/maximize/close. |
| Windows 10/11 (x64) | Pure-Rust crates and the CLI build and test in CI. The desktop app and Kafka client build is experimental. Rigel draws its own title bar and window buttons. Needs CMake, Perl and NASM to build the Kafka client from source. |

Shortcuts use Cmd on macOS and Ctrl elsewhere. There is no native menu bar off macOS;
every command is in the command palette (Ctrl+K or Ctrl+Shift+P).

## Quick start

```sh
./target/release/rigel new my-api                 # scaffold a collection
./target/release/rigel run my-api -e local        # run it
cargo run -p rigel-desktop --release -- my-api    # open it in the desktop app
cargo run -p rigel-desktop --release -- --demo    # or try the built-in demo API
```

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
my-api/
  rigel.toml                 # name, collection variables, auth, scripts
  environments/
    local.toml  prod.toml    # environments and their variables
  users/
    folder.toml              # folder-level auth and scripts
    get-user.req.toml        # one request per file
```

## Scripts

```js
pm.test("status is 200", () => pm.response.to.have.status(200));
pm.environment.set("token", pm.response.json().token);
```

Scripts run sandboxed: no file, process or raw network access (only `pm.sendRequest`),
a 64 MB memory cap and a 5 s timeout.

## Project layout

| Path | Purpose |
|---|---|
| `crates/rigel-model` | Data model and the on-disk TOML format |
| `crates/rigel-engine` | Variables, HTTP, auth schemes, networking, collection runner |
| `crates/rigel-script` | Sandboxed JavaScript (`pm.*`) |
| `crates/rigel-import` | Importers and exporters |
| `crates/rigel-codegen` | Code snippet generation |
| `crates/rigel-grpc`, `rigel-realtime`, `rigel-stream` | gRPC; WebSocket/SSE/Socket.IO/GraphQL subscriptions; Kafka |
| `crates/rigel-mcp` | MCP server for AI agents |
| `crates/rigel-workspace`, `rigel-vcs` | Fast workspace index, sessions, response cache; Git and GitHub |
| `crates/rigel-app-core` | GUI-independent editor engine and view-model |
| `crates/rigel-server` | Self-hosted team server |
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
