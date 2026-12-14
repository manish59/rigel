# 0014: One Safety window; policy enforced on every desktop send

**Status:** accepted

## Context

Policy, workspace trust, secret references, the secret scan, plugins and OAuth tokens all
existed in the engine and the CLI but had no desktop screens, and the desktop did not enforce
a policy or resolve secret references on a send at all.

## Decision

- **One sheet, six tabs** (`panels/safety`): Policy, Trusted folders, Secrets, Secret scan,
  Plugins, OAuth tokens. They share one place to look when something was blocked. Each tab
  has a palette entry; `RIGEL_OPEN_TOOL=policy|trust|secrets|scan|plugins|oauth-tokens`
  opens it for screenshots. The window lives for the session so a blocked send can leave its
  prompt there.
- **Every desktop send goes through the policy guard.** The effective policy is the org files
  (`RIGEL_POLICY`) plus the collection's `.rigel/policy.toml`, which applies only when the
  collection is trusted and no org policy sets `collection_policy = false`
  (`rigel_policy::load_effective`; the CLI's `cmd_policy::load` is a separate loader that
  applies the collection file only with `--trust-policy-files`, see RIGEL-AUDIT-007). A
  policy that cannot be loaded stops the send; it never falls back to "no policy". That
  includes a trusted collection's own `.rigel/policy.toml` that does not parse: sends, runs,
  protocol runs and mail sends use `Loaded::require_valid` and refuse until it is fixed; the
  Policy tab still shows the error. A refused send opens the Policy
  tab with the reason. A *confirm* decision can be approved for that one send; a *deny* cannot.
- **Secret references resolve on a send** in a trusted collection, through one shared
  resolver. Restricted mode never fetches them. Provider settings typed in the window are kept
  in memory for the session; nothing secret is written to disk. A value typed for the keychain
  goes only to the OS keychain; the file keeps a blank secret variable.
- **Secret scan fixes never show the secret.** "Move to keychain" and "read from env://NAME"
  replace the value in place with `{{NAME}}` and declare a secret variable. "Ignore" records a
  fingerprint (file, rule, redacted preview) in `.rigel/scan-ignore`, which `scan_dir` honours
  for the CLI too. `.rigel/.gitignore` (written by the run store) now keeps `policy.toml` and
  `scan-ignore` out of the ignore rule, because both are meant to be committed.
- **OAuth tokens** are listed masked from the app's `TokenCache`. "Refresh" drops the access
  token and keeps the refresh token, so the next request refreshes without a network call from
  the window.

## Not done

Runs started from the Runner and Runs windows are not yet guarded by the policy (the Policy tab
can explain them); the in-window enforcement covers single sends.
