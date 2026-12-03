# 0017: Auto-update with an Ed25519-signed manifest, independent of OS code signing

**Status:** accepted

## Context

`dist.update`, `gui.updates` and `dist.sbom` ask for updates the user can trust, an
enterprise can control, and release artifacts anyone can verify. Apple and Windows signing
certificates are not available yet, so OS code signing cannot be the trust anchor. Updates
must still be safe on day one: a compromised mirror, CDN, proxy or GitHub release asset must
not be able to run code on a user's machine. Package-manager installs (Homebrew, winget,
deb/rpm, cargo) already have an update path, and replacing their files behind the manager's
back breaks them.

Product rules that apply: safe by default, integrate rather than rebuild, fast and native,
no telemetry, enterprise controls in the open-source build (ADR 0004, 0010).

## Decision

**Signing.** Each release publishes, per channel (`stable`, `beta`), a manifest
`latest-<channel>.json` and a detached signature `latest-<channel>.json.sig` as GitHub
Release assets. The signature is Ed25519 over the exact manifest bytes, base64 encoded. The
app and CLI fetch `https://github.com/manish59/rigel/releases/latest/download/latest-<channel>.json`
(the base URL is replaceable by policy for an internal mirror). Public keys are compiled in
(`crates/rigel-update/src/keys.rs`, up to two for rotation). The private key is a base64
32-byte seed held only in the `RIGEL_UPDATE_SIGNING_KEY` Actions secret; the
`rigel-release-sign` tool (in `crates/rigel-update`) generates keys, builds the manifest from
the built artifacts and signs it.

**Manifest** (`schema = 1`): `channel`, `version` (semver), `pub_date` (RFC 3339), `notes`
(Markdown), `min_supported` (optional semver) and `assets`, a map from a target key to
`{url, sha256, size, kind}`. Target keys are `<product>-<os>-<arch>[-<variant>]`, e.g.
`desktop-macos-aarch64` (dmg), `desktop-windows-x86_64` (msi), `desktop-linux-x86_64`
(tar.gz), `desktop-linux-x86_64-appimage`, `cli-linux-aarch64` (tar.gz), `cli-windows-x86_64`
(zip). Unknown fields are ignored inside schema 1; any other schema is rejected.

**Verification order**, nothing runs before all pass: signature with a compiled-in key; schema;
channel matches the request; version is newer than the running one (a downgrade is refused
unless policy pins that exact version); the platform asset exists; the URL is https (http only
for loopback, which tests use); the download is capped at the declared size and its size and
SHA-256 must match the manifest. Release builds never read a key or base URL from the
environment; `RIGEL_UPDATE_TEST_PUBKEY` and `RIGEL_UPDATE_BASE_URL` exist only under
`debug_assertions`.

**Fetching** is plain reqwest with the app's proxy choice, a 15 s timeout for the manifest, and
a `User-Agent: rigel/<version> (<os>; <arch>)`. No identifiers, no query parameters, no
telemetry. Downloads go to a `.part` file in the cache directory and resume with `Range` when
the server supports it; a finished file is hashed again before use.

**Applying** depends on the install type, detected from the executable path:

| Install | What Rigel does |
|---|---|
| macOS `.app` (from the dmg) | mount the dmg (`hdiutil`, read-only), copy the bundle next to the current one, swap with two renames, relaunch. Not writable: "Open installer" |
| Windows MSI | run `msiexec /i <msi> /passive` after the app quits |
| Linux AppImage | write the new file next to `$APPIMAGE`, `chmod 755`, rename over it |
| Standalone CLI or desktop tarball | extract with the system `tar`, rename the new binary over the running one (Windows: move the old one aside first) |
| Homebrew, winget, deb/rpm, cargo, a development build | never self-update; show the exact command instead |

**Policy (MDM).** Managed settings come from, in order of precedence: macOS
`/Library/Managed Preferences/dev.rigel.Rigel.plist` (the app's bundle id; read with
`plutil`) or Windows `HKLM\Software\Policies\Rigel\Updates` (read with `reg query`), then
`/Library/Application Support/Rigel/policy.toml`, `%ProgramData%\Rigel\policy.toml` or
`/etc/rigel/policy.toml`. Keys under `[updates]`: `enabled`, `channel`, `pin_version`,
`base_url`, `auto_download`. A managed key overrides the user's setting and is shown locked.
An unreadable or invalid policy turns updates off (fail closed) and says why. The governance
policy format (`rigel-policy`) accepts and ignores an `[updates]` table, so one file can hold
both.

**SBOM and provenance.** The release workflow writes `SHA256SUMS`, a CycloneDX SBOM of the
workspace (`cargo cyclonedx`), GitHub build-provenance attestations for every artifact
(`actions/attest-build-provenance`), and the signed manifests. `docs/install-verify.md` shows
users how to check each.

## Consequences

* Update integrity does not depend on Apple or Microsoft certificates, TLS, GitHub or a
  mirror; it depends on one offline-held Ed25519 key. Losing that key means shipping a build
  with the second (rotation) key before the first is retired.
* Until the owner generates the key and fills `keys.rs`, builds report "updates are not
  configured in this build" instead of trusting anything.
* Without OS code signing, macOS Gatekeeper and Windows SmartScreen still warn on first
  install; an in-place update does not add a quarantine flag, so it does not warn again.
* Package-manager users keep their manager; Rigel only tells them the command.
* No differential updates; the full installer is downloaded (tens of MB).
* The manifest has no expiry, so a stale-but-valid manifest can be replayed; the downgrade
  check bounds the damage to "no update offered".
