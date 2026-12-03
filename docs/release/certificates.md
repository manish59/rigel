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
GitHub. The current Windows step in `release.yml` (which signs from a `.pfx` in
`WINDOWS_CERTIFICATE`) has to change to the cloud signing service you choose. Tell the lead
which option you picked and the workflow will be updated.

### Option A (recommended to try first): SignPath Foundation (free for open source)

- Free code signing for open-source projects, with a certificate held by SignPath Foundation.
- Requirements, roughly: an OSI-approved license (Apache-2.0 qualifies), a public repository,
  releases built on CI from that repository, and an active project. You apply and they review.
- The publisher shown by Windows is "SignPath Foundation" rather than your name.
- Signing runs from GitHub Actions: CI uploads the unsigned MSI/EXE and gets it back signed,
  with every signature traceable to a commit.
- Apply at <https://signpath.org>. Secrets: `SIGNPATH_API_TOKEN` and the organization and
  project ids they give you.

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

The auto-update lane adds a `keygen` command (see `docs/decisions/0017-auto-update.md` when it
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
- [ ] Windows option chosen (A, B or C) and applied for
- [ ] Windows secrets set and `release.yml` updated for that option
- [ ] Update signing key and a backup key generated; secret set; backups stored offline
- [ ] Test release tag (e.g. `v0.9.0-rc.1`) built, then signatures checked on a clean Mac and Windows machine
