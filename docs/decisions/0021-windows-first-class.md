# 0021: Windows is a first-class, release-blocking platform

Date: 2026-12-03. Status: accepted.

## Context

Most beta testers use Windows laptops, but Windows CI built only the pure-Rust crates and the
desktop window had never been opened on Windows. Collections are shared through git between
macOS, Linux and Windows users, so file names, line endings and paths must work on all three
whichever OS wrote them.

## Decision

- **CI gates Windows like the other OSes.** `clippy + test (windows)` runs the whole workspace
  (desktop and Kafka included) on windows-2022. `desktop smoke (windows-2022)` opens the real
  window (`rigel-desktop --smoke-test`), sends a request to the in-process demo API and uploads
  a screenshot. `MSI install smoke (windows)` builds the MSI with release.yml's command, installs
  it silently, runs both binaries from Program Files and uninstalls. `install scripts (*)` runs
  install.sh / install.ps1 against a fake local release. macOS/Linux desktop smoke and the
  Windows-on-ARM build report only (no GPU / not yet known to build).
- **Portable names, always.** Generated file and folder names are lower-case ASCII slugs of at
  most 60 bytes, never a Windows device name (`con` becomes `con_`), and unique in their folder
  ignoring case (`Users` and `users` get `users` and `users-2`). This applies on every OS, not
  only on Windows. `rigel_model::portable` has the rules.
- **Line endings are a checkout property, not content.** Collection files are read with CRLF
  turned into LF before parsing, so a `core.autocrlf=true` checkout loads the same bodies and
  scripts (no stray `\r` in a sent request). Rigel always writes LF; a deliberate CR is kept as
  the TOML `\r` escape, which survives any checkout. New collections get a `.gitattributes`
  with `*.toml text eol=lf`.
- **Paths:** containment checks canonicalize both sides; Windows comparisons ignore the `\\?\`
  prefix and case. Paths shown to people drop `\\?\` when it is safe. Secret scope ids hash a
  normalized Windows path, so the desktop and CLI agree.
- **Manifests:** both executables embed an application manifest through the MSVC linker
  (no new dependency): long-path aware, asInvoker, and for the desktop per-monitor-v2 DPI.
- **App data** that is local by nature (clones, imports, diagnostics, crash reports, captured
  traffic, plugins) lives under `%LOCALAPPDATA%`, never in the roaming profile.

## Consequences

- A collection with names that clash on Windows (created by hand on Linux) is not renamed
  automatically; new items avoid the clash and `portable::folder_problems` can report it.
- Paths deeper than 260 characters need Windows' LongPathsEnabled policy and, for git,
  `core.longpaths=true` (docs/install-windows.md).
