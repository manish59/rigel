#!/usr/bin/env bash
# Usage: build-appimage.sh <version> <arch: x86_64|aarch64> <binary> <outdir>
# Needs `appimagetool` on PATH (or APPIMAGETOOL=/path). Runs with
# APPIMAGE_EXTRACT_AND_RUN=1 so FUSE is not required (CI).
set -euo pipefail
version=$1 arch=$2 bin=$3 out=$4
root=$(cd "$(dirname "$0")/../.." && pwd)
appdir=$(mktemp -d)/Rigel.AppDir
mkdir -p "$appdir/usr/bin" "$out"
cp "$bin" "$appdir/usr/bin/rigel-desktop"
cp "$root/packaging/linux/dev.rigel.Rigel.desktop" "$appdir/"
cp "$root/packaging/icons/rigel-256.png" "$appdir/dev.rigel.Rigel.png"
cp "$root/packaging/icons/rigel-256.png" "$appdir/.DirIcon"
# Third-party notices (scripts/third_party_notices.py --out target/notices), RIGEL-AUDIT-002.
notices="$root/target/notices"
if [ ! -f "$notices/THIRD_PARTY_NOTICES.txt" ]; then
  echo "missing $notices: run python3 -I scripts/third_party_notices.py --out target/notices" >&2
  exit 1
fi
mkdir -p "$appdir/usr/share/doc/rigel-desktop"
cp -R "$notices/." "$appdir/usr/share/doc/rigel-desktop/"
cat > "$appdir/AppRun" <<'RUN'
#!/bin/sh
HERE=$(dirname "$(readlink -f "$0")")
exec "$HERE/usr/bin/rigel-desktop" "$@"
RUN
chmod +x "$appdir/AppRun"
export APPIMAGE_EXTRACT_AND_RUN=1
ARCH=$arch "${APPIMAGETOOL:-appimagetool}" --no-appstream "$appdir" "$out/rigel-desktop-$version-$arch.AppImage"
echo "$out/rigel-desktop-$version-$arch.AppImage"
