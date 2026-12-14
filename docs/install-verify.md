# Verifying Rigel downloads and updates

Every GitHub Release of Rigel carries four kinds of evidence. You can check any of them
without trusting the download server.

| Evidence | File | Proves |
|---|---|---|
| Checksums | `SHA256SUMS` | The file you have is the file that was published |
| Build provenance | GitHub attestation (no file) | The file was built by this repository's release workflow, from a given commit |
| SBOM | `rigel-X.Y.Z.cdx.json`, `rigel-desktop-X.Y.Z.cdx.json` (CycloneDX) | Which crates (and versions) are inside the binaries |
| Update manifest | `latest-stable.json`, `latest-beta.json` + `.sig` | Which files the in-app updater may install, signed with the Rigel release key |

OS code signing (Apple Developer ID, Windows Authenticode) is separate and is noted in each
release's notes. Until certificates exist, macOS asks you to confirm the first launch
(right-click > Open) and Windows SmartScreen may warn.

## 1. Checksums

Download `SHA256SUMS` next to your file, then:

```sh
sha256sum -c SHA256SUMS --ignore-missing          # Linux
shasum -a 256 -c SHA256SUMS --ignore-missing      # macOS
```

```powershell
# Windows: compare with the line for your file in SHA256SUMS
(Get-FileHash .\rigel-desktop-0.2.0-x86_64-pc-windows-msvc.msi -Algorithm SHA256).Hash.ToLower()
```

A checksum only shows the file matches the list; the next two checks show where the list
came from.

The install scripts (`install.sh`, `install.ps1`) do exactly this check, against the
`SHA256SUMS` of the same release: it catches a corrupt or truncated download, not a
compromised release or a rewritten download URL. For that, verify the build provenance (next
section) of the files you install. The scripts run nothing until they are fully downloaded:
their body is one function called on the last line.

## 2. Build provenance (GitHub attestations)

With the [GitHub CLI](https://cli.github.com/):

```sh
gh attestation verify rigel-desktop-0.2.0-aarch64-apple-darwin.dmg --repo manish59/rigel
```

The output names the workflow (`.github/workflows/release.yml`), the tag and the commit.
The SBOMs are attested to the binaries they describe as well:

```sh
gh attestation verify rigel-0.2.0-x86_64-unknown-linux-gnu.tar.gz --repo manish59/rigel \
  --predicate-type https://cyclonedx.org/bom
```

## 3. SBOM

The CycloneDX files list every Rust dependency (from `Cargo.lock`) with its version,
license and package URL. Feed them to your scanner, for example:

```sh
grype sbom:rigel-desktop-0.2.0.cdx.json
jq -r '.components[] | "\(.name) \(.version)"' rigel-0.2.0.cdx.json | sort | head
```

The SBOM covers the whole dependency graph for every platform; a given binary contains a
subset.

## 4. The update signature

The app and `rigel update` install only what `latest-<channel>.json` lists, and only if the
manifest's Ed25519 signature (`latest-<channel>.json.sig`, base64) verifies with a public key
compiled into Rigel. The public keys are in
[`crates/rigel-update/src/keys.rs`](../crates/rigel-update/src/keys.rs) (`RELEASE_KEYS`). To
check a manifest yourself with OpenSSL 3:

```sh
KEY=...   # a base64 key from RELEASE_KEYS
# Wrap the raw 32-byte key in the Ed25519 SubjectPublicKeyInfo header.
{ printf '\060\052\060\005\006\003\053\145\160\003\041\000'; printf '%s' "$KEY" | openssl base64 -d -A; } \
  | openssl pkey -pubin -inform DER -out rigel-update.pem
openssl base64 -d -A -in latest-stable.json.sig -out latest-stable.sig.bin
openssl pkeyutl -verify -pubin -inkey rigel-update.pem -rawin \
  -in latest-stable.json -sigfile latest-stable.sig.bin
# -> Signature Verified Successfully
```

Then compare the `sha256` and `size` the manifest lists for your platform with your file.
macOS ships LibreSSL as `/usr/bin/openssl`, which cannot do this; use OpenSSL 3 (for
example `brew install openssl@3`).

### What the updater checks, in order

1. The manifest signature, with a compiled-in key. Release builds never take a key from the
   environment or a file.
2. `schema` is 1 (an unknown schema is refused, so old apps fail safe).
3. The manifest is for the channel that was asked for.
4. The version is newer than the running one. Older versions are refused unless your
   organization pins exactly that version.
5. This platform has an asset, and its URL is https.
6. The download is no larger than the declared size, and its size and SHA-256 match.

Only then is anything unpacked or installed. Package-manager installs (Homebrew, winget,
`.deb`, `.rpm`, `cargo install`) never replace themselves; the app shows the command to run.
Update checks send no identifiers: only a `User-Agent` such as
`rigel-desktop/0.2.0 (macos; aarch64)`.

## For administrators: managed updates

A managed policy overrides the user's choices and shows them locked in Settings > Updates.
Sources, highest precedence first:

| Platform | Source |
|---|---|
| macOS | Configuration profile for `dev.rigel.Rigel` (`/Library/Managed Preferences/dev.rigel.Rigel.plist`), then `/Library/Application Support/Rigel/policy.toml` |
| Windows | `HKLM\Software\Policies\Rigel\Updates`, then `%ProgramData%\Rigel\policy.toml` |
| Linux | `/etc/rigel/policy.toml` |

```toml
# policy.toml (may also hold governance rules; see docs/policy.md)
[updates]
enabled = true                 # false: no checks at all
channel = "stable"             # or "beta"
pin_version = "0.2.0"          # install exactly this version and stay there (may downgrade)
base_url = "https://artifacts.example.internal/rigel"   # mirror of latest-<channel>.json(.sig)
auto_download = false
```

In a configuration profile, put the same keys in an `updates` dictionary. In the registry,
`enabled` and `auto_download` are `REG_DWORD` (0 or 1) and the others are `REG_SZ`.

A mirror must serve the release's `latest-<channel>.json` and `.sig` unchanged; the
signature still has to verify, so a mirror cannot change what gets installed. Point the
asset URLs at your mirror by re-hosting the files under the same names and serving a manifest
generated for them (`rigel-release-sign manifest --url-base ...`), signed by the Rigel
release key; otherwise keep `base_url` for the manifest only and allow the GitHub download
URLs through your proxy. A policy file that cannot be read or has an invalid value turns
updates off and says why, rather than falling back to defaults.
