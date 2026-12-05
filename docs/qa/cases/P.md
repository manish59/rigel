# Suite P: Install, update, platforms and CLI parity

P has no `--qa` window cases: install and update run outside the app, and the CLI is a
separate binary. Everything automated here runs without the network: installs come from a
fake release built from a local `rigel` binary and served on `127.0.0.1`, with `HOME` and the
install folders in temp directories; updates are checked against local mock servers with
test keys. `~/rigel-update.seed` is never read.

## P1 Install

### P1.1 – P1.6 `scripts/install.sh` against a fake local release

- **Preconditions:** `cargo build -p rigel-cli`
- **Steps:**
  1. `scripts/ci/test-install.sh target/debug/rigel` (the CI test: piped one-liner install,
     tampered checksum, missing release, uninstall).
  2. `scripts/qa/install-variations.sh target/debug/rigel` (QA variations below).
- **Expected:**

| Case | Variation | Expected |
|---|---|---|
| P1.1 | Full install into `RIGEL_APP_DIR` (macOS) | `Rigel.app` installed, ad-hoc signed (`codesign --verify`), no quarantine flag, `Info.plist` has the numeric version; installing again over it works |
| P1.2 | `--cli-only --version v<ver>` into a `RIGEL_BIN_DIR` with spaces | `rigel` installed and runs; no app; the "not on your PATH" note names the folder |
| P1.3 | Bad downloads | checksum mismatch, no `SHA256SUMS`, or an asset not listed in it: refused, nothing installed; a base URL without a version is refused |
| P1.4 | Bad options | unknown option and unknown channel exit 2 |
| P1.5 | `--check`, `--help` | prerequisites reported; usage lists `--cli-only` |
| P1.6 | `--uninstall` (twice) | the CLI and the app are removed; collections under `~/Documents/Rigel` are left in place |

- **Automated:** `scripts/ci/test-install.sh`, `scripts/qa/install-variations.sh`
- **Packages (manual):** DMG, MSI, zip, deb, rpm and AppImage are built by the release
  workflow only; open each on its platform (see the manual list).

## P2 Windows real laptop

`docs/windows-checklist.md` is the manual pass (Windows edition, display scaling, install,
first launch, sending, secrets in Credential Manager, import and run, proxy, git with
`core.autocrlf`, update, uninstall). Reviewed against today's features and extended with:
paths and user names with spaces, OneDrive Documents, long paths, Defender, dialogs at
100–175 % scaling, import/export/code snippets, API design and version control, and the
firewall prompt for the capture inbox and mock server.

## P3 Auto-update

### P3.1 Signed manifest, tamper, wrong key, channels (unit and integration tests)

- **Expected:** a signed manifest offers the update; a tampered manifest, a wrong key, an
  unknown schema and a manifest for the wrong channel are rejected; a downgrade is refused
  unless pinned; downloads verify hash and size, resume a partial file and keep it on cancel;
  installs replace the binary atomically (standalone, AppImage, macOS bundle) and never
  self-update package-manager installs.
- **Automated:** `crates/rigel-update/tests/flow.rs`, `crates/rigel-update/tests/apply.rs`
  (test keys, wiremock), `crates/rigel-cli/tests/update.rs` (`rigel update check` exit 10
  when an update exists, wrong key fails closed, policy can disable).

### P3.2 beta.1 → beta.2 on a real install (manual)

- [ ] Install beta.1; Settings → Updates → Check; install beta.2; the app restarts on the new version.

## P4 CLI parity

### P4.1 `rigel run`, reporters, exit codes

- **Automated:** `crates/rigel-cli/tests/e2e_runner.rs` (iterations, data files, bail,
  retries, parallel folders, shards, folder selection, hooks, every reporter writing a
  complete report, exit codes for success / failure / bad input).

### P4.2 `rigel send`

- **Automated:** `crates/rigel-cli/tests/send_and_test.rs` (expectations and the JSON
  envelope, body file with auth and variables, a request file from a collection, exit codes
  for usage and network errors).

### P4.3 Piping: the reader closes the pipe

- **Steps:** `rigel export <big collection> --format postman | head -c 10` (also `curl`, `har`).
- **Expected:** exit status 141, no panic message, no crash report.
- **Automated:** `crates/rigel-cli/tests/pipe.rs` (new; unix)

### P4.4 Import parity with the app

- **Expected:** `rigel import` and the desktop import a file or folder the same way
  (`rigel_import::import_path`): OpenAPI with relative `$ref`s resolves; a Bruno folder imports.
- **Automated:** `crates/rigel-import/tests/openapi.rs::import_path_resolves_refs_and_reads_folders`,
  `crates/rigel-cli/tests/import_paths.rs`, desktop `panels::import::logic::tests`.

## Manual checklist

- [ ] P-man.1 The one-line installers from GitHub on a clean macOS, Linux and Windows machine.
- [ ] P-man.2 Open the DMG (drag to Applications), MSI, zip, deb, rpm and AppImage; each starts.
- [ ] P-man.3 `docs/windows-checklist.md` on a real Windows 11 laptop.
- [ ] P-man.4 P3.2 (beta.1 → beta.2).
