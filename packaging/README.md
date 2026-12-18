# Release packaging

`.github/workflows/release.yml` builds and publishes everything. Push a tag
`vX.Y.Z` (must equal the workspace `version` in `Cargo.toml`) to publish a GitHub
Release. **Actions > Release > Run workflow** builds all packages as a dry run and
uploads them as the `release-dry-run` artifact without publishing.

## Artifacts

| Platform | CLI (`rigel`) | Desktop (`rigel-desktop`) |
|---|---|---|
| Linux x86_64, aarch64 (built on Ubuntu 22.04) | `.tar.gz`, `.deb`, `.rpm` | `.tar.gz`, `.deb`, `.rpm`, `.AppImage` |
| macOS aarch64, x86_64 | `.tar.gz` | `.dmg` containing `Rigel.app` |
| Windows x86_64 | `.zip` | `.msi` (WiX via cargo-wix), `.zip` |

Plus `SHA256SUMS`, build-provenance attestations
(`gh attestation verify <file> --repo manish59/rigel`), CycloneDX SBOMs
(`rigel-X.Y.Z.cdx.json`, `rigel-desktop-X.Y.Z.cdx.json`, also attested to the binaries), the
signed update manifests `latest-<channel>.json` + `.sig` (ADR 0018), a Homebrew formula
(`rigel.rb`) and cask (`rigel-desktop.rb`), and `winget-manifests-X.Y.Z.zip`. How users check
each one: [docs/install-verify.md](../docs/install-verify.md).

## Signed updates (ADR 0018)

The app (Settings > Updates) and `rigel update check|apply` read
`https://github.com/manish59/rigel/releases/latest/download/latest-<channel>.json` and install
only what it lists, after verifying its Ed25519 signature with a key compiled into
`crates/rigel-update/src/keys.rs`. The release job builds the manifests with
`rigel-release-sign` (in `crates/rigel-update`): a stable tag writes `latest-stable.json` and
`latest-beta.json`; a pre-release writes `latest-beta.json` and also uploads it to the latest
stable release, because `releases/latest/` never points at a pre-release.

One-time setup by the owner (until then releases carry no manifest and installed apps see no
updates; the workflow warns):

```sh
cargo run -p rigel-update --bin rigel-release-sign -- keygen --out rigel-update.seed
# prints the public key; the seed file is the private key (mode 0600)
```

1. Add the seed file's contents as the Actions secret `RIGEL_UPDATE_SIGNING_KEY`.
2. Paste the public key into `RELEASE_KEYS` in `crates/rigel-update/src/keys.rs` and release
   a build with it. Builds only trust keys they were compiled with.
3. Keep the seed offline (password manager or hardware-backed vault); delete local copies.

Rotation: add the new public key as the second `RELEASE_KEYS` entry, ship a release, then
switch the secret to the new seed and drop the old key a release later.

Test a manifest locally:

```sh
RIGEL_UPDATE_SIGNING_KEY=$(cat rigel-update.seed) \
  cargo run -p rigel-update --bin rigel-release-sign -- manifest --version 0.9.0-beta.1 \
  --channel stable --dist dist --out dist/latest-stable.json
cargo run -p rigel-update --bin rigel-release-sign -- sign dist/latest-stable.json
cargo run -p rigel-update --bin rigel-release-sign -- verify dist/latest-stable.json --key <public key>
```

Debug builds also accept `RIGEL_UPDATE_TEST_PUBKEY`, `RIGEL_UPDATE_BASE_URL` and
`RIGEL_UPDATE_POLICY` (a policy file) for local testing; release builds ignore them.
Screenshots of every Settings > Updates state: `docs/ui-audit/updates/` (`rigel-desktop --demo`
with `RIGEL_OPEN_TOOL=app-settings RIGEL_DEMO_UPDATE=uptodate|checking|available|downloading|ready|error|managed|disabled|package`).

## Layout

- `scripts/` build helpers (usable locally): `build-tarball.sh`, `build-macos-app.sh`,
  `build-dmg.sh`, `build-appimage.sh`, `gen-manifests.sh`, `release-notes.sh`, `gen-icons.sh`.
- `icons/` placeholder icon (`rigel.svg` source, PNGs, `.ico`, `.icns`); regenerate with
  `scripts/gen-icons.sh` (needs ImageMagick; `.icns` needs macOS `iconutil`).
- `linux/dev.rigel.Rigel.desktop`, `macos/Info.plist`, `windows/rigel-desktop.wxs`.
- `homebrew/*.rb.in`, `winget/*.yaml.in` templates filled by `gen-manifests.sh`.
- `.deb`/`.rpm` metadata lives in `[package.metadata.deb]` / `[package.metadata.generate-rpm]`
  of `crates/rigel-cli/Cargo.toml` and `apps/rigel-desktop/Cargo.toml`.

Local examples (after `cargo build --release`):

```sh
packaging/scripts/build-tarball.sh rigel 0.9.0-beta.1 aarch64-apple-darwin target/release/rigel dist
app=$(packaging/scripts/build-macos-app.sh 0.9.0-beta.1 target/release/rigel-desktop dist)
packaging/scripts/build-dmg.sh "$app" dist/Rigel.dmg
cargo deb -p rigel-cli --no-build            # Linux
cargo generate-rpm -p crates/rigel-cli       # Linux
```

## Code signing (optional)

Signing runs only when the secrets exist; otherwise artifacts are unsigned and the
release notes say so. Add them under Settings > Secrets and variables > Actions.

| Secret | Purpose |
|---|---|
| `APPLE_CERTIFICATE` | base64 of a "Developer ID Application" `.p12` (`base64 -i cert.p12`) |
| `APPLE_CERTIFICATE_PASSWORD` | password of that `.p12` |
| `APPLE_SIGNING_IDENTITY` | e.g. `Developer ID Application: Name (TEAMID)` |
| `APPLE_ID` | Apple ID email, for notarization |
| `APPLE_PASSWORD` | app-specific password for that Apple ID |
| `APPLE_TEAM_ID` | 10-character team id |
| `WINDOWS_CERTIFICATE` | base64 of an Authenticode `.pfx` |
| `WINDOWS_CERTIFICATE_PASSWORD` | password of that `.pfx` |

Without the Apple secrets the `.app` is ad-hoc signed (first launch: right-click > Open).
Notarization needs all of the first six; the `.dmg` is stapled. Windows signs
`rigel.exe`, `rigel-desktop.exe` and the `.msi`.

## Publishing to package managers (manual, not automated)

Both files are attached to each release with real checksums.

- **Homebrew:** the tap is [manish59/homebrew-tap](https://github.com/manish59/homebrew-tap).
  After each release, copy the release's `rigel.rb` to `Formula/rigel.rb` and `rigel-desktop.rb`
  to `Casks/rigel-desktop.rb` there and push. Users: `brew install manish59/tap/rigel` and
  `brew install --cask manish59/tap/rigel-desktop`.
- **winget:** unzip `winget-manifests-X.Y.Z.zip`, then for each package dir run
  `wingetcreate submit <dir>` (or open a PR against `microsoft/winget-pkgs` under
  `manifests/r/Rigel/Rigel/X.Y.Z/`). Validate first with `winget validate <dir>`.

## Notes

- Linux runtime deps: `.deb` declares libxkbcommon0, libxkbcommon-x11-0, libwayland-client0,
  libvulkan1, libfontconfig1, libx11-xcb1 (+ `$auto` shlibs); `.rpm` requires libxkbcommon,
  libxkbcommon-x11, vulkan-loader, fontconfig, libwayland-client, libxcb (+ auto ELF deps).
- Linux CI deps for the desktop build: `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev
  libvulkan-dev libx11-xcb-dev libfontconfig-dev cmake` (rdkafka builds librdkafka with cmake
  and vendored OpenSSL). Windows also needs NASM (installed by the workflow).
- The icon is a generated placeholder; replace `icons/rigel.svg` and rerun `gen-icons.sh`.
