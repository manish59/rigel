# Task: Kubernetes

Decision: [ADR 0050](../decisions/0050-kubernetes.md). Feature ids `k8s.*`.

## Owner's request
Using a kubeconfig profile (for example a `profile.yaml`) that is never saved in the git repo:
see contexts, clusters and namespaces and switch between them, see pods, get logs and grep
them, open bash in a container, run commands, and the most useful everyday features.

## Lane 1: library and CLI (done)

### Files owned
`crates/rigel-k8s/**`, `crates/rigel-cli/src/cmd_k8s.rs`, registration in
`crates/rigel-cli/src/main.rs`, `crates/rigel-cli/Cargo.toml`, root `Cargo.toml` and
`Cargo.lock`, ADR 0050 and the decisions index, this file, the Kubernetes subsection of
`SECURITY.md`, `k8s.*` rows in `docs/features.toml`. New dependencies: `kube`,
`k8s-openapi`, `crossterm`.

### Commands (`rigel k8s`)
`profile add|list|remove|set|trust`, `contexts`, `use`, `namespaces`, `pods`, `describe`,
`events`, `deployments`, `services`, `logs`, `exec`, `shell`, `port-forward`,
`rollout restart`, `scale`, `delete pod`. Target: `--profile` (or `RIGEL_K8S_PROFILE`, or
the only profile) or `--kubeconfig`; `--kube-context`, `-n`. `--json` on everything except
`logs`, `exec`, `shell` and `port-forward`. `logs --context`/`-C` is grep context, so the
Kubernetes context flag is `--kube-context`.

### Tests
`cargo test -p rigel-k8s`: unit tests, a wiremock API server, and a fake websocket server for
exec, shell and port-forward. Against a real cluster (reads only):
`RIGEL_K8S_TEST_KUBECONFIG=<file> cargo test -p rigel-k8s -- --ignored`.

## Lane 2: desktop (done)
A Kubernetes window (rail More menu, View menu, command palette) on top of `rigel-k8s`.

### Files owned
`apps/rigel-desktop/**`, this file, `k8s.*` rows in `docs/features.toml`. The workspace crate
`rigel-k8s` is added to the desktop app's dependencies.

### What it does
- profile, context and namespace choosers; add (file chooser, import or link, warnings and the
  exact programs before anything is saved), remove, approve changed programs, "Allow exec" and
  "Allow changes" switches (off by default);
- pods (filter, label selector), pod details and events, logs (follow, since, last N, previous,
  container, grep, several pods by selector), commands with exit code, port forwards with a
  status bar indicator, deployments (restart, scale), delete pod, services, events; changes are
  confirmed.

Code: `apps/rigel-desktop/src/panels/kube/`. Profile calls run on blocking threads; sessions
use `interactive_auth: false`. Logs and command output keep at most 10,000 lines / 4 MiB.

### Tests
`cargo test -p rigel-desktop kube` (fake API server, in-memory secrets).

### Left out
- No embedded terminal: the UI stack has no terminal emulator, so the window copies the
  `rigel k8s shell` command.
- No all-namespaces pod list, grep context lines, log timestamps, or keyboard shortcut.
- Permissions changed with the CLI are picked up when the window is opened again. Until then
  port forwards that are already running keep running, even if the CLI turned exec off.
  Stop them in the window, or reopen it.
- A permission change in the window reconnects to the same context and namespace and closes
  the open pod and its logs.
- Not yet looked at on a screen (layout is checked by element bounds in tests) or used against
  a real cluster. Exec output is covered by the library's tests only, not by a window test.

## Not in lane 1
- MCP and agent tools (ADR 0050).
- `docs/cli.md` section, the crate table in `CLAUDE.md` and `ARCHITECTURE.md`.
- `rigel secrets reset --all` also sets aside imported kubeconfigs; its prompt does not say so.
- Port-forward to services and deployments; `cp`; `top`; ConfigMap viewing; jobs, stateful sets,
  nodes and custom resources; watch mode for lists; exec with stdin from a pipe.
- OIDC token refresh, SOCKS proxies.
