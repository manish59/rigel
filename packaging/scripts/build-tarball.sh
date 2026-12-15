#!/usr/bin/env bash
# Usage: build-tarball.sh <rigel|rigel-desktop> <version> <platform-label> <binary> <outdir>
# Produces <outdir>/<product>-<version>-<label>.tar.gz (.zip when label contains "windows").
set -euo pipefail
product=$1 version=$2 label=$3 bin=$4 out=$5
root=$(cd "$(dirname "$0")/../.." && pwd)
name="$product-$version-$label"
parent=$(mktemp -d)
stage="$parent/$name"
mkdir -p "$stage" "$out"
cp "$bin" "$stage/"
# Third-party notices (scripts/third_party_notices.py --out target/notices), RIGEL-AUDIT-002.
notices="$root/target/notices"
if [ ! -f "$notices/THIRD_PARTY_NOTICES.txt" ]; then
  echo "missing $notices: run python3 -I scripts/third_party_notices.py --out target/notices" >&2
  exit 1
fi
cp "$root/LICENSE" "$root/README.md" "$stage/"
cp -R "$notices/." "$stage/"
if [ "$product" = rigel-desktop ] && [[ "$label" == *linux* ]]; then
  cp "$root/packaging/linux/dev.rigel.Rigel.desktop" "$stage/"
  cp "$root/packaging/icons/rigel-256.png" "$stage/dev.rigel.Rigel.png"
fi
if [ "$product" = rigel-desktop ] && [[ "$label" == *windows* ]]; then
  # scripts/install.ps1 points the Start menu shortcut at it (the .exe has no icon resource).
  cp "$root/packaging/icons/rigel.ico" "$stage/"
fi
out=$(cd "$out" && pwd)
if [[ "$label" == *windows* ]]; then
  if command -v 7z >/dev/null; then
    (cd "$parent" && 7z a -tzip -bso0 "$out/$name.zip" "$name")
  else
    (cd "$parent" && zip -qr "$out/$name.zip" "$name")
  fi
  echo "$out/$name.zip"
else
  tar -C "$parent" -czf "$out/$name.tar.gz" "$name"
  echo "$out/$name.tar.gz"
fi
