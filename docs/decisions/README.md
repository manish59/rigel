# Architecture decision records

Short records of the decisions that shape Rigel: the context, the choice, and what follows
from it. `ARCHITECTURE.md` (design and decisions log) and `REQUIREMENTS.md` (scope and product
focus) remain the sources of truth. These records explain *why*, and link back to them.

Format: `NNNN-title.md` with **Status**, **Context**, **Decision** and **Consequences**. A
superseded decision keeps its file and gets `Status: superseded by NNNN`.

| # | Decision | Status |
|---|---|---|
| [0001](0001-gui-toolkit-gpui.md) | Desktop UI toolkit: gpui, not Tauri or iced | accepted |
| [0002](0002-toml-on-disk-format.md) | On-disk format: TOML, one file per request | accepted |
| [0003](0003-quickjs-scripting.md) | Scripting: QuickJS with a Postman-compatible `pm.*` API | accepted |
| [0004](0004-apache-2-fully-open-source.md) | Apache-2.0, fully open source, no paid edition | accepted |
| [0005](0005-end-to-end-testing-focus.md) | Product focus: end-to-end testing of full-stack apps | accepted |
| [0006](0006-defer-server-and-enterprise.md) | Team server and enterprise features deferred | superseded by 0010 |
| [0007](0007-github-sign-in-server-auth.md) | GitHub sign-in as the default server login | accepted, paused |
| [0008](0008-aws-lc-rs-tls-provider.md) | TLS: rustls with the aws-lc-rs provider | accepted |
| [0009](0009-wasm-plugin-system.md) | Extensions as sandboxed WASM plugins | accepted, not built |
| [0010](0010-server-and-enterprise-in-scope.md) | Server and enterprise in scope; desktop-first, lean baseline | accepted |
| [0011](0011-http3-deferred-until-reqwest-stabilizes.md) | HTTP/3: not enabled until reqwest stabilizes it | superseded by 0039 |
| [0013](0013-saved-runs-and-run-history.md) | Saved run configurations and local run history | accepted |
| [0014](0014-proxy-interceptor-without-mitm.md) | Proxy and interceptor: plain HTTP and tunnels, no man-in-the-middle | accepted |
| [0015](0015-browser-step-over-cdp.md) | Browser step: an installed Chrome/Edge driven over the DevTools Protocol | accepted |
| [0016](0016-ai-features-in-release-2.md) | AI and MCP features move to release 2.0 | accepted |
| [0017](0017-testenv-real-service-stack.md) | One local Docker stack for the live suites; RustFS stands in for MinIO | accepted |
| [0018](0018-auto-update.md) | Auto-update with an Ed25519-signed manifest, independent of OS code signing | accepted |
| [0019](0019-git-native-team-mode.md) | Git-native team mode: collaboration through the git host, tickets via a collection request, server paused | accepted |
| [0020](0020-problem-reports-without-telemetry.md) | Problem reports through prefilled GitHub issues, no telemetry | accepted |
| [0021](0021-windows-first-class.md) | Windows is a first-class, release-blocking platform | accepted |
| [0022](0022-reusable-connections.md) | Reusable named connections: in the collection, without credentials, tagged by environment | accepted; UX superseded by 0027 |
| [0023](0023-reusable-messaging-and-storage-connections.md) | Reusable messaging, storage and observability connections: same model as databases, Kafka in messaging/ | accepted; UX superseded by 0027 |
| [0024](0024-cloud-queues-receive-n-and-release.md) | Cloud queues (SQS, Pub/Sub, Service Bus): "Receive N" and release at once, never watched; waits take only the match | accepted |
| [0025](0025-open-folder-never-walks-unbounded.md) | Opening a folder never walks an unbounded tree: a bounded search shows a chooser; loading and errors show in place | accepted |
| [0026](0026-collection-tabs-in-the-title-bar.md) | Collection tabs in the title bar reuse the one open path; drafts park in the session store, else the prompt | accepted; title-bar strip superseded by 0032 |
| [0027](0027-connections-default-values-and-environment-overrides.md) | Connections: Default values plus per-environment overrides; one editor and a grid for every kind | accepted; per-environment parts superseded by 0038 |
| [0028](0028-secret-sources-team-secrets-and-audit.md) | Secret source per environment, age-encrypted team secrets in the repo, local hash-chained audit log with SIEM forwarding, admin policy | Deferred |
| [0029](0029-workspace-view-bulk-import-and-secret-free-exports.md) | Workspace view of a folder of collections, bulk Postman import, exports never carry credentials | accepted |
| [0030](0030-projects-environments-only-and-secret-policy.md) | Project = one app = one repo; environments are the only place for variables; secrets by field, provider format, name and shape, kept out of git by a pre-commit hook; in-app git screens removed | accepted |
| [0032](0032-left-navigation-rail.md) | A left navigation rail (Collections, Environments, Connections, History, tools, Settings) replaces the collection tabs in the title bar | accepted |
| [0033](0033-project-first-start-local-default-environment.md) | Project-first start: every entry point lands in a project ("Make this a project?", imports ask which project); every new project starts with a green `local` environment holding `base_url` | accepted |
| [0034](0034-test-services-and-fake-identity-provider.md) | Test services and a fake identity provider | Proposed |
| [0036](0036-connections-in-one-window.md) | Every connection (databases, messaging, storage, logs & traces, browser) is listed, added, edited and tested in the Connections window, grouped by what a test uses it for; the settings Integrations tab and the sidebar list are removed | superseded by 0038 |
| [0037](0037-secrets-vault-with-one-master-key.md) | Secret values live in one AES-256-GCM vault file per project under one OS-protected master key (one keychain item, DPAPI on Windows): at most one prompt per process; amends the storage wording of 0030 | accepted |
| [0038](0038-connections-in-the-sidebar-project-scope.md) | Connections live in the left sidebar (groups by kind, status dots, icon buttons, a New connection picker with tabs) and belong to the project: one set of values per connection, `{{variables}}` for what differs per environment, no `[env.<name>]` sections or tabs; the environment switch tests again; environment variables are plain key = value | accepted |
| [0039](0039-http3-with-quinn-and-h3.md) | HTTP/3 with quinn and h3 behind the engine's send path, not reqwest's unstable feature | accepted |
| [0040](0040-hand-written-smtp-client.md) | Outbound mail uses a small hand-written SMTP client (no `lettre`): no new dependency tree, full control over injection, TLS and secret handling | accepted |
| [0042](0042-import-connections-from-docker-compose.md) | Import connections from a Docker Compose file: known images only, preview with ticks and editable names, passwords to the project vault (files hold `password_var`), localhost or service name with an optional host alias, bounded YAML reading with the existing `serde-saphyr` (no new dependency) | accepted |
| [0043](0043-keep-python-and-comply-with-the-lgpl.md) | Keep Python scripting (LGPL-3.0 malachite, statically linked) and comply: third-party notices, FSF texts and the LGPL crates' source in every release, generated from Cargo.lock and checked in CI | accepted |
| [0050](0050-kubernetes.md) | Kubernetes through kubeconfig profiles kept outside projects (encrypted copy or linked path), read-only by default, consent for credential programs, no agent access yet | accepted |
