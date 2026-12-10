# 0034: Test services and a fake identity provider

Date: 2026-12-09. Status: proposed (owner's goal, 2026-12-09). Builds on the capture
servers (wave 8, `docs/capture.md`), the mock server, the project layout of
[0030](0030-projects-environments-only-and-secret-policy.md) and the rail of
[0032](0032-left-navigation-rail.md).

## Context

The owner: "build like google oauth2 so that we dont need to build everything; once we
build in dev we can set up everything later". A full-stack app depends on outside
services (mail, SMS, webhooks, an identity provider, other APIs). Rigel already caught
mail, SMS and webhooks, and mocked APIs, but each was a separate tool, there was no
identity provider, and CI had no single way to start "the same set the developer uses".

## Decision

- **Test services** is one panel (rail entry, `panels/services/`) and one command
  (`rigel services up|down|status|init`) over one project file,
  `services/services.toml`: a switch and a port for Mail, SMS, Webhooks, OAuth/OIDC and
  Mock servers. The panel shows what to set in the app, with Copy and "Copy .env block".
  Chosen over a `rigel-project.toml` section so the services' files (switches, test users)
  sit together in `services/` and the project manifest stays small.
- **One inbox per app.** The panel starts mail, SMS, webhooks and the identity provider in
  the Inbox's capture servers (`InboxView::start_with`), so `pm.mail` and `pm.oauth` work
  in sends and runs, and captured items survive a restart of the set. The mock is the
  Mocks window's server.
- **Attach, don't double-bind.** `rigel services up` runs the set in a background process
  with a token-protected control endpoint on `127.0.0.1:0` (`.rigel/services.json`,
  owner-only, git-ignored). `rigel run --capture` attaches to it (script calls are
  forwarded) instead of failing to bind the same ports.
- **`capture.oidc`** lives in `rigel-capture` (`src/oidc/`): one server, every preset at
  once under its own issuer path (Google, Entra, GitHub, Auth0, Okta, Keycloak, Cognito,
  Generic), with the real providers' endpoint names and claim shapes, so switching to the
  real provider is configuration only. RS256 via `aws-lc-rs` (already in the tree through
  rustls; no new crate). Faults on demand from scripts (`pm.oauth.fault`) and a local
  admin API (`/_rigel/...`).
- **Keys outside the project.** One RSA key per project in the per-user config folder
  (`oidc-keys/<project id>.der`), never in git. Test users and clients are in
  `services/oidc.toml` (in git); the only secret there is the fixed, labelled dev secret.
- **Safe by default.** Loopback binds only; implicit flow and password grant off; PKCE
  required for public clients; exact redirect URIs, or loopback-only when none are
  listed; bad clients and redirect URIs get an error page, never a redirect; the login
  page is unbranded ("Rigel test login (<preset>-compatible)"), escaped, and served with a
  script-free CSP.
- **Mail preview.** gpui cannot render HTML, and the app should not. The Inbox shows
  Plain, HTML (sanitized, as text) and Raw tabs; "Open preview" writes a sanitized page
  (allow-list sanitizer, remote images and CSS blocked unless the user allows them, strict
  CSP) to the cache folder and opens it in the browser.

## Consequences

- One more trust boundary: the identity provider mints tokens for anyone who can reach
  it. It is loopback-only and its key is per project, so only apps on this machine that
  were configured to trust this issuer accept them.
- The fake does not check what the real provider will (consent screens, domain
  verification, HTTPS-only redirects, rate limits); `docs/test-services.md` says so.
- Not built: persisting issued refresh tokens across restarts, SAML, device code flow.
