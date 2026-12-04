# 0020: Problem reports through prefilled GitHub issues, no telemetry

Date: 2026-12-03. Status: accepted.

## Context

Beta testers need an easy way to report problems with useful diagnostics. Rigel is
safe by default and has no telemetry. Nothing may leave the machine without the user
seeing it first.

## Decision

- A shared crate, `crates/rigel-diag`, collects diagnostics: version and commit, OS,
  architecture, install type, UI state, the last error shown and the last 50 lines of a
  small local log. It also captures crashes and builds issue links.
- Every text passes through a scrubber before it is shown or stored. The scrubber runs
  the `rigel-secretscan` detectors and masks credential headers, `key=value` secrets,
  URL userinfo, query strings and fragments, environment values (replaced by `$NAME`),
  the home path (shown as `~`) and the user name. Collection contents, request bodies
  and environment values are never collected.
- The desktop app ("Report a problem…" and "Request a feature…") and `rigel bug-report`
  build a URL to `https://github.com/manish59/rigel/issues/new`. The URL prefills the
  issue form fields by their ids. The app opens that URL in the browser, and the user
  reviews the issue and submits it on GitHub. The app makes no network calls of its own.
  The dialog shows a read-only preview of exactly the diagnostics that will be included.
- URLs are kept under about 7,500 characters. Longer diagnostics go to the clipboard
  instead, and the form asks the user to paste them.
- A panic hook writes a scrubbed crash report to `<data>/diagnostics/crashes/`, keeping
  at most 5. On the next launch a banner offers to report the crash. Nothing is uploaded.
- The repository URL is one constant (`rigel_diag::issue::REPO_URL`). Only debug and
  test builds can override it, with `RIGEL_ISSUE_REPO`.

## Consequences

- Reporters need a GitHub account. Rigel needs no backend, token or crash service.
- The issue form field ids in `.github/ISSUE_TEMPLATE/*.yml` are now a contract with
  `rigel-diag`, so a comment in each template says so.
- Masking is best effort and may miss a secret in an unusual format. The preview lets the
  user check before anything is shared.
