#!/usr/bin/env bash
# Regenerate placeholder icons from packaging/icons/rigel.svg.
# Needs ImageMagick (`magick`); the .icns step also needs macOS `iconutil`.
set -euo pipefail
cd "$(dirname "$0")/../icons"
for s in 16 32 48 64 128 256 512 1024; do
  magick -background none -density 384 rigel.svg -resize "${s}x${s}" "rigel-$s.png"
done
magick rigel-16.png rigel-32.png rigel-48.png rigel-64.png rigel-128.png rigel-256.png rigel.ico
if command -v iconutil >/dev/null; then
  rm -rf rigel.iconset && mkdir rigel.iconset
  cp rigel-16.png   rigel.iconset/icon_16x16.png
  cp rigel-32.png   rigel.iconset/icon_16x16@2x.png
  cp rigel-32.png   rigel.iconset/icon_32x32.png
  cp rigel-64.png   rigel.iconset/icon_32x32@2x.png
  cp rigel-128.png  rigel.iconset/icon_128x128.png
  cp rigel-256.png  rigel.iconset/icon_128x128@2x.png
  cp rigel-256.png  rigel.iconset/icon_256x256.png
  cp rigel-512.png  rigel.iconset/icon_256x256@2x.png
  cp rigel-512.png  rigel.iconset/icon_512x512.png
  cp rigel-1024.png rigel.iconset/icon_512x512@2x.png
  iconutil -c icns rigel.iconset -o rigel.icns
  rm -rf rigel.iconset
fi
