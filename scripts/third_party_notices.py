#!/usr/bin/env python3
"""Build the third-party license notices shipped with every Rigel artifact (RIGEL-AUDIT-002).

Usage:
    python3 -I scripts/third_party_notices.py --out DIR [--check]

Reads `cargo metadata` (locked, default features, so the `python` feature and its LGPL
malachite crates are included), walks the normal (shipped) dependencies of the `rigel` and
`rigel-desktop` binaries, and writes into DIR:

    THIRD_PARTY_NOTICES.txt   every crate: name, version, license, source, and the license and
                              notice files it publishes (identical texts printed once)
    LICENSE, NOTICE           Rigel's own Apache-2.0 license and notice
    licenses/LGPL-3.0.txt     the GNU LGPL v3 and GPL v3 texts (LGPL-3.0 section 4(b))
    licenses/GPL-3.0.txt
    licenses/js/*             licenses of the JavaScript libraries embedded in the binary
    licenses/fonts/*          licenses of the fonts embedded for PDF reports (ADR 0045)
    LGPL-NOTICE.txt           which LGPL code is in the binary and how to relink it

With --lgpl-sources FILE.tar.gz it also packs the exact source of the LGPL crates, to attach
to the release. With --check it also fails (exit 1) when a shipped crate has no license expression or file,
when an embedded font has no <Family>.LICENSE next to it,
when an LGPL crate is shipped without the LGPL notice, or when the FSF texts were altered.
Only the Python standard library is used. Cargo must have fetched the sources (cargo fetch).
"""

import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARIES = ("rigel-cli", "rigel-desktop")
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")
# SHA-256 of the FSF texts (gnu.org/licenses/lgpl-3.0.txt and gpl-3.0.txt).
FSF_TEXTS = {
    "LGPL-3.0.txt": "da7eabb7bafdf7d3ae5e9f223aa5bdc1eece45ac569dc21b3b037520b4464768",
    "GPL-3.0.txt": "3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986",
}


def metadata():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        # cargo writes UTF-8; Windows' default code page (cp1252) cannot decode it.
        encoding="utf-8",
    ).stdout
    return json.loads(out)


def shipped(meta):
    """Packages reachable from the binaries through normal (not dev or build) edges."""
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [p["id"] for p in meta["packages"] if p["name"] in BINARIES and p["source"] is None]
    if len(roots) != len(BINARIES):
        sys.exit("third_party_notices: binary packages not found in cargo metadata")
    seen, stack = set(), list(roots)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    members = set(meta["workspace_members"])
    return sorted(
        (pkgs[i] for i in seen if i not in members),
        key=lambda p: (p["name"], p["version"]),
    )


def license_files(pkg):
    """License and notice files the crate publishes, as (relative name, text)."""
    d = Path(pkg["manifest_path"]).parent
    found = {}
    if pkg.get("license_file"):
        f = d / pkg["license_file"]
        if f.is_file():
            found[pkg["license_file"]] = f
    for f in sorted(d.iterdir()):
        if f.is_file() and f.name.lower().startswith(LICENSE_PREFIXES):
            found.setdefault(f.name, f)
    return [(n, f.read_text(encoding="utf-8", errors="replace")) for n, f in found.items()]


def is_lgpl(pkg):
    """LGPL with no other choice (`MIT OR LGPL-2.1` is used under MIT)."""
    alts = (pkg.get("license") or "").replace("/", " OR ").split(" OR ")
    return all("LGPL" in a for a in alts) and any("LGPL" in a for a in alts)


def write(out, check, sources=None):
    meta = metadata()
    pkgs = shipped(meta)
    problems = []
    out.mkdir(parents=True, exist_ok=True)
    shutil.copy(ROOT / "LICENSE", out / "LICENSE")
    shutil.copy(ROOT / "NOTICE", out / "NOTICE")
    lic = out / "licenses"
    (lic / "js").mkdir(parents=True, exist_ok=True)
    for name, want in FSF_TEXTS.items():
        src = ROOT / "packaging" / "licenses" / name
        if hashlib.sha256(src.read_bytes()).hexdigest() != want:
            problems.append(f"packaging/licenses/{name} is not the unaltered FSF text")
        shutil.copy(src, lic / name)
    js = sorted((ROOT / "crates/rigel-script/vendor/licenses").glob("*.LICENSE"))
    for f in js:
        shutil.copy(f, lic / "js" / f.name)
    # Fonts bundled for PDF evidence reports: <Family>-<Style>.otf|ttf with <Family>.LICENSE.
    font_dir = ROOT / "crates/rigel-assure/fonts"
    fonts = sorted(font_dir.glob("*.LICENSE"))
    (lic / "fonts").mkdir(parents=True, exist_ok=True)
    for f in fonts:
        shutil.copy(f, lic / "fonts" / f.name)
    for f in sorted([*font_dir.glob("*.otf"), *font_dir.glob("*.ttf")]):
        family = f.stem.split("-")[0]
        if not (font_dir / f"{family}.LICENSE").is_file():
            problems.append(f"font {f.name}: no {family}.LICENSE in crates/rigel-assure/fonts")

    texts = {}  # sha -> (text, [crate labels])
    lines = [
        "Rigel: third-party software notices",
        "",
        "Rigel is licensed under the Apache License 2.0 (LICENSE, NOTICE). The `rigel` and",
        "`rigel-desktop` binaries also contain the third-party Rust crates listed below, under",
        "their own licenses, the JavaScript libraries whose licenses are in licenses/js/, and",
        "the fonts of PDF reports whose licenses are in licenses/fonts/.",
        "Some crates are under the GNU LGPL v3: see LGPL-NOTICE.txt and licenses/.",
        "Generated by scripts/third_party_notices.py from Cargo.lock (default features).",
        "",
        f"{len(pkgs)} crates.",
        "",
        "=" * 78,
        "Crates",
        "=" * 78,
        "",
    ]
    for p in pkgs:
        label = f"{p['name']} {p['version']}"
        files = license_files(p)
        if not p.get("license") and not files:
            problems.append(f"{label}: no license expression and no license file")
        src = p.get("repository") or p.get("homepage") or "crates.io"
        refs = []
        for name, text in files:
            h = hashlib.sha256(text.encode()).hexdigest()[:12]
            texts.setdefault(h, (text, []))[1].append(f"{label} ({name})")
            refs.append(f"[{h}] {name}")
        lines.append(f"{label}  license: {p.get('license') or 'see file'}  source: {src}")
        lines.append(
            "    texts: " + (", ".join(refs) if refs else "none published in the crate; "
                             "the license is the SPDX expression above")
        )
    # Crates that publish no license file: the standard text of each license they name
    # (packaging/licenses/spdx/<id>.txt, from the SPDX license list).
    bare_ids = set()
    for p in pkgs:
        if not license_files(p):
            expr = (p.get("license") or "").replace("/", " OR ").replace("(", " ").replace(")", " ")
            bare_ids.update(t for t in expr.split() if t not in ("OR", "AND", "WITH"))
    spdx_dir = ROOT / "packaging" / "licenses" / "spdx"
    lines += ["", "=" * 78, "License and notice texts", "=" * 78, ""]
    for i in sorted(bare_ids):
        f = spdx_dir / f"{i}.txt"
        if not f.is_file():
            if "LGPL" not in i and "GPL" not in i:
                problems.append(f"no standard text for license {i} (add packaging/licenses/spdx/{i}.txt)")
            continue
        lines.append("-" * 78)
        lines.append(f"[{i}] standard text, for the crates above that publish no license file")
        lines.append("-" * 78)
        lines.append(f.read_text(encoding="utf-8").rstrip())
        lines.append("")
    for h, (text, users) in sorted(texts.items(), key=lambda kv: kv[1][1][0]):
        lines.append("-" * 78)
        lines.append(f"[{h}] used by: " + "; ".join(users))
        lines.append("-" * 78)
        lines.append(text.rstrip())
        lines.append("")
    lines += ["", "=" * 78, "Embedded JavaScript libraries (crates/rigel-script/vendor/)", "=" * 78, ""]
    for f in js:
        lines.append("-" * 78)
        lines.append(f.name.removesuffix(".LICENSE"))
        lines.append("-" * 78)
        lines.append(f.read_text(encoding="utf-8").rstrip())
        lines.append("")
    lines += ["", "=" * 78, "Embedded fonts (crates/rigel-assure/fonts/, PDF reports)", "=" * 78, ""]
    for f in fonts:
        lines.append("-" * 78)
        lines.append(f.name.removesuffix(".LICENSE"))
        lines.append("-" * 78)
        lines.append(f.read_text(encoding="utf-8").rstrip())
        lines.append("")
    (out / "THIRD_PARTY_NOTICES.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")

    lgpl = [p for p in pkgs if is_lgpl(p)]
    notice = [
        "GNU LGPL v3 components in Rigel",
        "",
        "The `rigel` and `rigel-desktop` binaries are built with the `python` feature, which",
        "statically links these crates, licensed under the GNU Lesser General Public License v3",
        "(licenses/LGPL-3.0.txt, which incorporates licenses/GPL-3.0.txt):",
        "",
    ]
    notice += [f"  {p['name']} {p['version']}  ({p.get('repository') or 'crates.io'})" for p in lgpl]
    notice += [
        "",
        "Their source code is published on crates.io at these exact versions and is attached",
        "to each Rigel release (malachite-sources-<version>.tar.gz). Rigel's own source is",
        "Apache-2.0 at https://github.com/manish59/rigel, so you can rebuild Rigel against a",
        "modified version of these crates; docs/legal/lgpl.md explains how. Builds without the",
        "`python` feature contain none of them.",
    ]
    (out / "LGPL-NOTICE.txt").write_text("\n".join(notice) + "\n", encoding="utf-8")

    if sources:
        # The exact source of every LGPL crate in the binary, for the release (LGPL-3.0 4(d)).
        sources.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(sources, "w:gz") as tar:
            for p in lgpl:
                d = Path(p["manifest_path"]).parent
                tar.add(d, arcname=f"{p['name']}-{p['version']}")
        print(f"third_party_notices: LGPL sources -> {sources}")
    if lgpl and not (lic / "LGPL-3.0.txt").is_file():
        problems.append("LGPL crates are shipped but licenses/LGPL-3.0.txt is missing")
    print(f"third_party_notices: {len(pkgs)} crates, {len(texts)} distinct texts, "
          f"{len(lgpl)} LGPL crates, {len(js)} JS licenses, {len(fonts)} font licenses -> {out}")
    if check and problems:
        for p in problems:
            print(f"error: {p}", file=sys.stderr)
        return 1
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--lgpl-sources", type=Path, help="also write the LGPL crates' sources here (.tar.gz)")
    a = ap.parse_args()
    return write(a.out.resolve(), a.check, a.lgpl_sources.resolve() if a.lgpl_sources else None)


if __name__ == "__main__":
    sys.exit(main())
