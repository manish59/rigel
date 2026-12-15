# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

This applies to the Windows installer (`.msi`) and the Windows programs `rigel.exe` and
`rigel-desktop.exe` published on the
[releases page](https://github.com/manish59/rigel/releases). Until SignPath approves the
project, Windows builds are unsigned and the release notes say so.

## What gets signed

- Only binaries built from this repository's source by the GitHub Actions workflow
  [`release.yml`](../.github/workflows/release.yml) on GitHub-hosted runners. Nobody signs a
  binary built on their own machine.
- SignPath signs `rigel.exe`, `rigel-desktop.exe`, the same two programs inside the MSI, and
  then the MSI. The configuration is
  [`.github/signpath/artifact-configuration.xml`](../.github/signpath/artifact-configuration.xml):
  every signed file must say product name `Rigel` and the version of the release.
- Third-party libraries are compiled into the programs from source (`Cargo.lock`); Rigel ships
  no separately signed third-party files.

## Team roles

| Role | Who |
|---|---|
| Committers and reviewers | [@manish59](https://github.com/manish59), the repository owner. Changes from anyone else (pull requests) are reviewed by a committer before they are merged. |
| Approvers | [@manish59](https://github.com/manish59). Every release signing request is approved by hand in SignPath. |

All team members use multi-factor authentication on GitHub and SignPath.

## Privacy policy

Rigel has no telemetry, no account and no analytics. It sends requests only to the systems
you test, when you send or run them.

One exception is automatic: the desktop app checks for a new version of Rigel on GitHub
(`github.com/manish59/rigel`) 30 seconds after it starts when a day has passed since the last check, and then daily while it runs. The check is an
HTTPS request for the release information. It sends nothing about you or your projects; like
any web request it carries your IP address, and its `User-Agent` names the Rigel program,
version, operating system and processor type (for example `rigel-desktop/0.9.0 (windows;
x86_64)`).
Turn it off in **Settings → Updates**, or for a whole organization with the policy
`HKLM\Software\Policies\Rigel\Updates` `enabled = 0` (Windows), which can also point updates
at your own mirror (`base_url`).

## Reporting a problem

If a signed Rigel file behaves in a way you did not expect, or you think a signature was
misused, open an issue at <https://github.com/manish59/rigel/issues> or report it privately
through [GitHub security advisories](https://github.com/manish59/rigel/security/advisories/new).
