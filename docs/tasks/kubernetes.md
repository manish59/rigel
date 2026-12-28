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

## Lane 2: desktop (later)
A Kubernetes screen in the rail on top of `rigel-k8s`:
- profile picker and "Add profile" (file dialog, imported or linked, the program consent dialog,
  insecure-TLS warning), context and namespace switchers;
- pods, deployments, services and events tables with refresh; pod detail;
- log viewer (`Session::logs`: follow, grep, context) with bounded scrollback;
- exec, and a shell only with a real terminal emulator widget (the stream is raw);
- port-forward list with stop buttons; restart, scale, delete behind a confirmation;
- permissions shown and changed per profile.

`ProfileStore` calls block (files, keychain): run them off the UI thread. Connect with
`interactive_auth: false`.

## Not in lane 1
- MCP and agent tools (ADR 0050).
- `docs/cli.md` section, the crate table in `CLAUDE.md` and `ARCHITECTURE.md`.
- `rigel secrets reset --all` also sets aside imported kubeconfigs; its prompt does not say so.
- Port-forward to services and deployments; `cp`; `top`; ConfigMap viewing; jobs, stateful sets,
  nodes and custom resources; watch mode for lists; exec with stdin from a pipe.
- OIDC token refresh, SOCKS proxies.
