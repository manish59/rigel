# LGPL code in Rigel (`python` feature)

Rigel is Apache-2.0. Its Python scripting engine, RustPython, depends on the `malachite`
big-integer crates, which are licensed under the **GNU Lesser General Public License v3**
(LGPL-3.0-only). The `rigel` and `rigel-desktop` binaries are built with the `python` feature
(on by default), so those crates are statically linked into them.

This page says what Rigel ships to meet the LGPL's terms and how you can exercise your rights
under it. It is not legal advice, and it has not been reviewed by a lawyer.

## Which crates

`malachite-base`, `malachite-bigint`, `malachite-nz` and `malachite-q`, at the versions in
`Cargo.lock`. Every artifact lists the exact versions in `LGPL-NOTICE.txt`. Builds without the
`python` feature (`cargo build --no-default-features ...`) contain none of them.

## What every artifact contains

Every release archive, package and installer (tarball, zip, `.deb`, `.rpm`, AppImage,
macOS app, MSI) contains, next to the binary or in its documentation folder:

| File | What |
|---|---|
| `LICENSE`, `NOTICE` | Rigel's Apache-2.0 license and notice |
| `THIRD_PARTY_NOTICES.txt` | every Rust crate in the binary (name, version, license, source) with the license and notice files it publishes, standard texts for crates that publish none, and the licenses of the embedded JavaScript libraries |
| `LGPL-NOTICE.txt` | the LGPL crates in the binary and where their source is |
| `licenses/LGPL-3.0.txt`, `licenses/GPL-3.0.txt` | the unaltered FSF license texts |

`scripts/third_party_notices.py` generates them from `Cargo.lock` during the release and in CI
(`--check` fails when a shipped crate has no license, when a license text is missing, or when
the FSF texts were altered). Paths in each format:

* archives: the top folder of the archive;
* `.deb`: `/usr/share/doc/<package>/`; `.rpm`: `/usr/share/licenses/<package>/`;
* AppImage: `usr/share/doc/rigel-desktop/` inside the image;
* macOS: `Rigel.app/Contents/Resources/Notices/`;
* Windows MSI: the install folder (`LICENSE.txt`, `NOTICE.txt`, ...).

## The source of the LGPL crates

Each release attaches `malachite-sources-<version>.tar.gz`: the exact source of the LGPL crates
the binaries were built from, taken from the crates.io packages Cargo verified against
`Cargo.lock`. The same sources are on crates.io (`https://crates.io/crates/malachite-base`,
...) and upstream at https://github.com/mhogrefe/malachite.

## Rebuilding Rigel with a modified malachite

Rigel's full source is available under Apache-2.0, so you can rebuild it against your own copy
of the LGPL crates:

1. Get Rigel's source at the release tag and the malachite sources (the release tarball above,
   or a clone of upstream at the same version).
2. Change malachite as you like.
3. Point Cargo at your copy in Rigel's root `Cargo.toml`:

   ```toml
   [patch.crates-io]
   malachite-base = { path = "../malachite/malachite-base" }
   malachite-nz = { path = "../malachite/malachite-nz" }
   malachite-q = { path = "../malachite/malachite-q" }
   malachite-bigint = { path = "../malachite/malachite-bigint" }
   ```

4. Build: `cargo build --release -p rigel-cli -p rigel-desktop` (without `--locked`, since the
   patch changes `Cargo.lock`).

The result is a Rigel that uses your modified library. Rust links crates statically, so a
rebuild from source, not a relink of object files, is how Rigel offers this.
