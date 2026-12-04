#!/usr/bin/env bash
# Usage: build-dmg.sh <Rigel.app> <dmg-path>
set -euo pipefail
app=$1 dmg=$2
stage=$(mktemp -d)
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
# An explicit size (contents + 20% + 20 MB): hdiutil's own estimate is sometimes too small
# and fails with "No space left on device" (seen on the Intel CI runner with 100+ GB free).
size_mb=$(( $(du -sm "$stage" | cut -f1) * 12 / 10 + 20 ))
ok=0
for attempt in 1 2 3; do
  if hdiutil create -volname Rigel -srcfolder "$stage" -size "${size_mb}m" -ov -format UDZO "$dmg" >/dev/null; then
    ok=1
    break
  fi
  echo "hdiutil create failed (attempt $attempt); retrying" >&2
  rm -f "$dmg"
  sleep 5
done
rm -rf "$stage"
[ "$ok" = 1 ] || { echo "could not create $dmg" >&2; exit 1; }
echo "$dmg"
