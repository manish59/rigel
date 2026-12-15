#!/usr/bin/env bash
# Usage: build-macos-app.sh <version> <binary> <outdir>   -> <outdir>/Rigel.app
# Signs with $APPLE_SIGNING_IDENTITY (hardened runtime) when set, ad-hoc otherwise.
set -euo pipefail
version=$1 bin=$2 out=$3
root=$(cd "$(dirname "$0")/../.." && pwd)
app="$out/Rigel.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/rigel-desktop"
# Bundle versions are numeric only: 0.9.0-beta.1 -> 0.9.0 (the full version is in About).
sed "s/@VERSION@/${version%%-*}/g" "$root/packaging/macos/Info.plist" > "$app/Contents/Info.plist"
cp "$root/packaging/icons/rigel.icns" "$app/Contents/Resources/Rigel.icns"
# Third-party notices (scripts/third_party_notices.py --out target/notices), RIGEL-AUDIT-002.
notices="$root/target/notices"
if [ ! -f "$notices/THIRD_PARTY_NOTICES.txt" ]; then
  echo "missing $notices: run python3 -I scripts/third_party_notices.py --out target/notices" >&2
  exit 1
fi
mkdir -p "$app/Contents/Resources/Notices"
cp -R "$notices/." "$app/Contents/Resources/Notices/"
plutil -lint "$app/Contents/Info.plist" >/dev/null
if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$app"
else
  codesign --force --sign - "$app"
fi
echo "$app"
