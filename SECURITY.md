# Security policy

## Supported versions

Rigel is pre-1.0. Security fixes land on `main` and in the latest release.

## Reporting a vulnerability

**Please do not report security vulnerabilities in public issues, discussions or pull requests.**

Report them privately through GitHub:
[**Report a vulnerability**](https://github.com/manish59/rigel/security/advisories/new)
(Security tab → *Report a vulnerability*).

Please include:
- the affected component (CLI, desktop app, server, MCP server, a specific crate) and version or commit;
- steps to reproduce, or a proof of concept;
- the impact as you understand it.

We aim to acknowledge reports within 3 business days and to agree on a fix and
disclosure timeline with you. We credit reporters in the advisory unless you prefer
to stay anonymous.

## Scope

Of particular interest:
- secret leakage (secrets written to disk, logs, reports, or agent/MCP output unmasked);
- script sandbox escapes (file, process or network access from `pm.*` scripts);
- MCP policy bypasses (host allow-lists, method rules, confirmations);
- server authentication, RBAC, SSO and audit-log integrity issues;
- path traversal from collection files, and malicious Git repositories.
