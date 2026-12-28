# 0050: Kubernetes through kubeconfig profiles, read-only by default

Date: 2026-12-28. Status: accepted (first slice: library and CLI).

## Context

End-to-end testing of a full-stack app often ends in the cluster it runs on: which pods are up,
what they logged, what a command inside one answers. The owner asked to use a kubeconfig (for
example a `profile.yaml`) that is **never** saved in the project's git repository, and to see
contexts, namespaces and pods, read and search logs, open a shell and run commands.

"Integrate, don't rebuild" applies: this is not a cluster manager. It covers what a tester does
while a test fails, and nothing about creating or editing resources.

## Decision

- **A new crate, `rigel-k8s`,** holds everything: async, typed results, streamed logs, exec and
  port-forward, no printing. `rigel k8s` in the CLI and, later, a desktop panel are thin layers
  over it.
- **`kube` and `k8s-openapi`** (both Apache-2.0) as the client, with rustls and aws-lc-rs
  (ADR 0008), no OpenSSL. Running `kubectl` instead was rejected: it would have to be installed,
  its output parsed, and it offers no safety rules of its own. `crossterm` gives the CLI raw
  mode and the terminal size.
- **Profiles live outside projects.** `profile add` stores an encrypted copy of the kubeconfig
  (with its certificate and key files embedded) in the secrets vault (ADR 0037) under the
  app-level scope `k8s`; `--link` stores only the path. Settings (permissions, approved
  programs, selected context and namespace) are in `profiles.toml` in the user's config folder
  (`$RIGEL_DATA_DIR/k8s` when set). No project file mentions any of it. `KUBECONFIG` and
  `~/.kube/config` are never picked up by themselves.
- **Read-only by default.** `exec`, `shell` and `port-forward` need `allow-exec` on the
  profile; restart, scale and delete need `allow-write` and a confirmation. A kubeconfig used
  directly (`--kubeconfig`) is always read-only. The library enforces the permissions, so a
  future front end cannot skip them.
- **Local programs need consent.** A kubeconfig's `exec:` plugin or auth-provider command runs
  on this computer. Rigel shows it and asks before the first use, remembers a SHA-256 over
  the command, arguments, environment and everything that decides where the credentials go
  (server, proxy, TLS settings, certificate authority), and refuses when that changes
  (`rigel k8s profile trust` approves again). This matters most for `--link`.
- **No MCP or agent access in this slice.** An agent with exec in a cluster is a different risk
  from an agent sending HTTP requests; it needs its own policy rules, redaction of command
  output and confirmations before it is exposed.

## Consequences

- New dependencies: `kube` 5.3, `k8s-openapi` 0.29 (bindings for Kubernetes 1.33; newer
  servers work, newer fields are ignored), `crossterm` 0.29.
- Not built into `kube`'s features: `oidc` and `oauth`. An `auth-provider: oidc` entry uses
  its stored `id-token` without refreshing it; GKE needs `gke-gcloud-auth-plugin` (the
  `exec:` form Google has required since 1.26). Proxies: http and https, not SOCKS.
- The credential program runs once or twice per command (the client asks for headers and for a
  client certificate separately).
- A shell passes the container's terminal output through unchanged, as `kubectl exec -it` does.

## Rejected

- **Kubeconfig in the project, secrets blanked.** One missed field and a cluster credential is
  in git history.
- **Writable by default with a "production" flag.** A profile nobody configured would be able
  to delete things.
- **A permission per command.** Two switches (exec, write) are what people can keep in mind.
