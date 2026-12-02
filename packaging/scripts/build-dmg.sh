#!/usr/bin/env bash
# Usage: build-dmg.sh <Rigel.app> <dmg-path>
set -euo pipefail
app=$1 dmg=$2
stage=$(mktemp -d)
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -volname Rigel -srcfolder "$stage" -ov -format UDZO "$dmg" >/dev/null
rm -rf "$stage"
echo "$dmg"
