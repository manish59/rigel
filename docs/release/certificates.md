# Signing certificates for the 1.0 release

What the owner needs to obtain and where each piece goes. Signing is what stops macOS from
saying "Rigel can't be opened because Apple cannot check it for malicious software" and Windows
SmartScreen from saying "Windows protected your PC".

Prices and eligibility rules change. Check them on the vendor's site before paying.

## Summary

| Platform | What | Cost | Lead time | GitHub secrets |
|---|---|---|---|---|
| macOS | Apple Developer Program + Developer ID Application certificate | $99/year | 1-2 days (individual); up to 2-3 weeks (organization, needs a D-U-N-S number) | `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` |
| Windows | Cloud code signing (SignPath Foundation, Azure Trusted Signing, or a CA's cloud HSM) | free to ~$10/month (cloud) or $200-500/year (CA) | days to weeks (identity validation) | depends on the option (see below) |
| Linux | No certificate. A GPG key for the apt/rpm repositories | free | minutes | `LINUX_GPG_KEY`, `LINUX_GPG_PASSPHRASE` (when the repos are set up) |
| Auto-update (all) | Rigel's own Ed25519 update key | free | minutes | `RIGEL_UPDATE_SIGNING_KEY` |

Start the Apple and Windows applications now: they are the only steps with a waiting period.

## 1. macOS: Apple Developer ID

### Individual or organization?

- **Individual**: fastest. Apple shows **your legal name** as the developer in the Gatekeeper
  dialogs and in the certificate. Fine for an open-source project run by one person.
- **Organization**: shows the organization's name, but needs a legal entity and a free
  [D-U-N-S number](https://developer.apple.com/support/D-U-N-S/), which can take up to two weeks.

You can enroll as an individual now and move to an organization later. Certificates are not
transferred: you would issue new ones, which is a routine change.

### Steps

1. **Enroll.** Sign in at <https://developer.apple.com/programs/enroll/> with an Apple Account
   that has two-factor authentication. Pay $99. Wait for the "Welcome to the Apple Developer
   Program" email.
2. **Create a certificate signing request** on your Mac: open *Keychain Access*, choose
   *Keychain Access > Certificate Assistant > Request a Certificate From a Certificate
   Authority*, enter your email, choose *Saved to disk*. This also creates the private key in
   your login keychain.
3. **Create the certificate.** At <https://developer.apple.com/account/resources/certificates>
   click **+**, choose **Developer ID Application** (not "Apple Development" and not "Mac App
   Distribution"), upload the request file and download the `.cer`. Only the account holder can
   create Developer ID certificates.
4. **Install it.** Double-click the `.cer`. Check it is there with its private key:

   ```sh
   security find-identity -v -p codesigning
   # 1) ABC123... "Developer ID Application: Your Name (TEAMID1234)"
   ```

   The quoted string is `APPLE_SIGNING_IDENTITY`, and the part in parentheses is `APPLE_TEAM_ID`.
5. **Export it for CI.** In Keychain Access, under *My Certificates*, right-click "Developer ID
   Application: ...", choose *Export*, save as `rigel-devid.p12` and set a strong password
   (this is `APPLE_CERTIFICATE_PASSWORD`).
6. **App-specific password for notarization.** At <https://account.apple.com>, open *Sign-In
   and Security > App-Specific Passwords* and create one named "rigel-notarize". This is
   `APPLE_PASSWORD`. `APPLE_ID` is your Apple Account email.
7. **Store the secrets** (from the repo directory; values come from stdin, so they stay out of
   your shell history):

   ```sh
   base64 -i rigel-devid.p12 | gh secret set APPLE_CERTIFICATE
   gh secret set APPLE_CERTIFICATE_PASSWORD     # paste, then Ctrl-D
   gh secret set APPLE_SIGNING_IDENTITY         # Developer ID Application: Your Name (TEAMID1234)
   gh secret set APPLE_TEAM_ID                  # TEAMID1234
   gh secret set APPLE_ID                       # your Apple Account email
   gh secret set APPLE_PASSWORD                 # the app-specific password
   ```

8. **Clean up.** Store `rigel-devid.p12` and its password in your password manager as a
   backup, then delete the file from disk. The certificate is valid for 5 years.

### Check a signed build

`.github/workflows/release.yml` already signs (hardened runtime, timestamp), notarizes with
`notarytool` and staples. After a tagged pre-release:

```sh
codesign --verify --deep --strict --verbose=2 /Applications/Rigel.app
spctl --assess --type execute --verbose=4 /Applications/Rigel.app   # "accepted, source=Notarized Developer ID"
xcrun stapler validate Rigel.dmg
```

## 2. Windows: code signing

**Important:** since June 2023, certificate authorities only issue code-signing keys on
hardware (a USB token or a cloud HSM). You can no longer get a `.pfx` file you could upload to
GitHub.

**Chosen: Option A, SignPath Foundation.** `release.yml` signs through SignPath as soon as the
secret `SIGNPATH_API_TOKEN` exists; without it the Windows job ships unsigned builds, as
before. The policy the project publishes is [docs/code-signing-policy.md](../code-signing-policy.md).

### Option A: SignPath Foundation (free for open source)

- Free code signing for open-source projects, with a certificate held by SignPath Foundation.
  The publisher Windows shows is "SignPath Foundation" rather than your name.
- Conditions (<https://signpath.org/terms>): an OSI license (Apache-2.0), no proprietary
  code, actively maintained, already released in the form to be signed, built from source on
  GitHub-hosted runners, multi-factor authentication for every team member on GitHub and
  SignPath, a published code signing policy, product name and version set on every signed
  file, and **a person approves every release signing request**.

#### What is already done in the repository

- `rigel.exe` and `rigel-desktop.exe` carry Windows version information (product `Rigel`, the
  release version; `build.rs` of each). The desktop program also gets the Rigel icon.
- `release.yml`, job *Windows x86_64*: builds, packages the MSI, uploads the unsigned files as
  the artifact `windows-unsigned`, submits it with `signpath/github-action-submit-signing-request@v3`,
  waits for approval (up to about 6 hours), puts the signed files back, checks every signature
  with `Get-AuthenticodeSignature`, then builds the archives from the signed programs.
- [`.github/signpath/artifact-configuration.xml`](../../.github/signpath/artifact-configuration.xml):
  signs both programs, the programs inside the MSI, then the MSI, and enforces the product
  name and version.
- The code signing policy is linked from the README and the release notes.

#### What the owner does

1. **Turn on multi-factor authentication** on GitHub (already needed) and later on SignPath.
2. **Apply** at <https://signpath.org> (the *Apply* form). Give the repository URL, the
   releases page, and the policy page `docs/code-signing-policy.md`. They review the project;
   this can take days to weeks.
3. **When approved**, SignPath creates an organization for you. In it:
   - Add the trusted build system **GitHub.com** and link it to the project.
   - Install the **SignPath GitHub App** on the repository (for origin verification).
   - Create the project with slug `rigel` (or set the variable below to your slug).
   - Create the signing policies `test-signing` and `release-signing` (SignPath Foundation
     sets up the release certificate; release-signing requires manual approval).
   - Create an artifact configuration with slug `windows-release` and paste
     `.github/signpath/artifact-configuration.xml`. Check that the paths inside `<msi-file>`
     match what SignPath's editor shows for the MSI.
   - Create a CI user with *submitter* rights on both policies and copy its API token.
4. **Store the token and ids in GitHub** (from the repo directory):

   ```sh
   gh secret set SIGNPATH_API_TOKEN               # paste the CI user's token, then Ctrl-D
   gh variable set SIGNPATH_ORGANIZATION_ID --body "<organization id>"
   # Only if your slugs differ from the defaults:
   gh variable set SIGNPATH_PROJECT_SLUG --body "rigel"
   gh variable set SIGNPATH_RELEASE_POLICY --body "release-signing"
   gh variable set SIGNPATH_TEST_POLICY --body "test-signing"
   gh variable set SIGNPATH_ARTIFACT_CONFIGURATION --body "windows-release"
   ```

5. **Test** with *Run workflow* on `release.yml` from `main` (not a tag): it uses the
   `test-signing` policy and publishes nothing. Then tag a release; approve its request in
   SignPath when the Windows job waits.
6. **Check** on a clean Windows machine: right-click the MSI → *Properties* → *Digital
   Signatures* shows "SignPath Foundation". SmartScreen may still warn for the first
   downloads until the signature builds reputation (see below).

### Option B: Azure Trusted Signing (Microsoft, about $10/month)

- Microsoft's managed signing service. Windows shows your validated name as the publisher.
- Needs an Azure subscription and identity validation. Eligibility for **individual**
  developers has been limited to some countries (it started with the US and Canada), so check
  the current rules first.
- Steps: create a *Trusted Signing account*, complete *identity validation*, create a
  *certificate profile* (Public Trust), and create an app registration (service principal) with
  the "Trusted Signing Certificate Profile Signer" role.
- Secrets: `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, plus the endpoint,
  account and profile names. CI uses Microsoft's `azure/trusted-signing-action`.

### Option C: OV certificate from a certificate authority with cloud signing

- Examples: SSL.com (eSigner), DigiCert (KeyLocker), Sectigo, Certum (cheaper open-source
  certificates; with a smart card for local signing, or their cloud service for CI).
- Typically $200-500/year, plus cloud signing fees for CI. Identity validation takes days.
- Use the CA's cloud signing tool in CI. A USB token cannot be used from GitHub-hosted runners.

### About SmartScreen

A new signature, of any kind, starts with no reputation, so the first downloads may still show
a SmartScreen warning ("unrecognized app") until enough users have installed it. EV
certificates no longer skip this. Signing is still required: unsigned installers are blocked
much more aggressively and cannot build reputation.

## 3. Linux

No certificate authority is involved.

- **AppImage / tar.gz**: covered by SHA256SUMS, the build provenance attestation and the update
  signature (added by the auto-update lane).
- **apt/rpm repositories** (when we host them): create a dedicated GPG key and keep it offline:

  ```sh
  gpg --quick-generate-key "Rigel Release Signing <release@your-domain>" ed25519 sign 3y
  gpg --armor --export-secret-keys release@your-domain | gh secret set LINUX_GPG_KEY
  gh secret set LINUX_GPG_PASSPHRASE
  ```

## 4. Rigel's update signing key (all platforms)

This key signs the update manifest that installed copies of Rigel check before updating. It is
separate from Apple and Windows signing, and works before you have either certificate.

The auto-update lane adds a `keygen` command (see `docs/decisions/0018-auto-update.md` when it
lands). When it does:

1. Generate the key on your own machine, not in CI.
2. Put the private key in the GitHub secret `RIGEL_UPDATE_SIGNING_KEY`.
3. Keep an offline backup (password manager plus a printed or USB copy). **If this key is lost,
   installed copies cannot verify future updates** until users reinstall. The app supports a
   second key for rotation, so generate a backup key at the same time and keep it offline.
4. The public key goes into the source code, which is safe to publish.

## 5. Checklist

- [ ] Apple Developer Program enrollment submitted
- [ ] Developer ID Application certificate created and exported
- [ ] Six `APPLE_*` secrets set
- [x] Windows option chosen: A, SignPath Foundation
- [ ] SignPath Foundation application submitted and approved
- [x] `release.yml` updated for SignPath
- [ ] `SIGNPATH_API_TOKEN` secret and `SIGNPATH_ORGANIZATION_ID` variable set
- [ ] Update signing key and a backup key generated; secret set; backups stored offline
- [ ] Test release tag (e.g. `v0.9.0-rc.1`) built, then signatures checked on a clean Mac and Windows machine
