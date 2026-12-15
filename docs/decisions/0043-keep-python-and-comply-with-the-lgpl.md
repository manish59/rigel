# 0043: Keep Python scripting and comply with the LGPL

Date: 2026-12-14. Status: accepted (owner decision, 2026-12-14). Resolves the open question in
[0012](0012-python-scripting-on-rustpython.md); finding RIGEL-AUDIT-002 of the 1.0 audit.

## Context

Python scripting (RustPython, the `python` feature, on by default) statically links the
`malachite` crates, which are LGPL-3.0-only. The 1.0 audit found that no release artifact
carried third-party notices at all: not Rigel's own NOTICE, not the MIT/BSD notices of ~1,200
crates, not the LGPL and GPL texts, not the licenses of the embedded JavaScript libraries.

Options: drop Python from the default build, replace the big-integer backend (RustPython
depends on malachite directly), or keep Python and meet the LGPL's terms.

## Decision

Keep Python; it matters to users' tests. Comply:

- `scripts/third_party_notices.py` builds, from `Cargo.lock`, `THIRD_PARTY_NOTICES.txt`
  (every shipped crate with its license files, standard texts for crates without one, the
  JavaScript licenses), `LGPL-NOTICE.txt`, the unaltered FSF LGPL-3.0 and GPL-3.0 texts, and
  copies of LICENSE and NOTICE. No new dependency.
- Every artifact ships them (archives, `.deb`, `.rpm`, AppImage, macOS app, MSI).
- Each release attaches the exact source of the LGPL crates (`malachite-sources-<v>.tar.gz`).
- `docs/legal/lgpl.md` explains how to rebuild Rigel with a modified malachite.
- CI runs the generator with `--check` on every change, so a new crate without a license,
  a missing standard text or an altered FSF text fails the build.

## Consequences

- Releases grow by about 2 MB of text per artifact, plus one source tarball per release.
- This is our reading of the licenses, not legal advice; a legal review is recommended before
  a 1.0 release.
- A future option remains: move Python to a separately licensed plugin.
