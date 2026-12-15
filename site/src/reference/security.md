# Security model

Rigel is built to be safe by default. This page is a summary. The full policy and threat model are
in [SECURITY.md](https://github.com/manish59/rigel/blob/main/SECURITY.md).

## Report a vulnerability

Please do **not** use public issues. Use GitHub's private
[Report a vulnerability](https://github.com/manish59/rigel/security/advisories/new) form
(Security tab).

## Safe by default

| Area | Default |
|---|---|
| **Secrets** | Never written to files. Kept in an encrypted per-project vault, or in `RIGEL_SECRET_*` in CI. Masked in the app, reports and agent output. |
| **Untrusted projects** | A project you cloned or imported runs **restricted**: requests send, but no scripts run, proxy and TLS overrides are ignored, and database, message, WebSocket and gRPC items are refused. You trust a project once with **Trust this collection** or `rigel trust`. |
| **Scripts** | Sandboxed: no file, process or raw network access, a memory cap and a timeout. |
| **Databases** | Read-only. Writes need `allow_writes = true`. Values go in bound parameters. |
| **Production** | A production environment is read-only and writes ask first. |
| **Capture servers** | Bind to `127.0.0.1`. Nothing is relayed. |
| **Mail previews** | Mail is shown as text. A preview is sanitized, runs no scripts and blocks remote images unless you allow them. |
| **Host aliases** | Apply only inside Rigel, never to your hosts file. Ignored in untrusted projects. |
| **Updates** | Signed. A mismatched signature is refused. Install scripts check `SHA256SUMS`. |

## Be careful with

- **Secrets in auth fields.** A token pasted straight into an Authorization field is saved in the
  request file. Use a secret variable and write `{{token}}`.
- **Trusting projects.** Trust a project only if you are willing to run its scripts.
- **Capture on all interfaces.** `--allow-remote` lets anyone who can reach the port add items.
- **Load tests.** Test only systems you own or are allowed to test.

## No telemetry

Rigel sends no telemetry about you or your usage.

The desktop app's only automatic network call is an update check on GitHub, 30 seconds after
it starts when a day has passed since the last check, and then daily while it runs; turn it off in **Settings → Updates**. The check sends no
information about you or your projects; like any web request it carries your IP address, and its
`User-Agent` names the Rigel version, operating system and processor type. Organizations can
turn it off or point it at their own mirror with a managed policy
([details](https://github.com/manish59/rigel/blob/main/docs/code-signing-policy.md#privacy-policy)).
