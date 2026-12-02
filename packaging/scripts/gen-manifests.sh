#!/usr/bin/env bash
# Usage: gen-manifests.sh <version> <dir-with-assets-and-SHA256SUMS> <outdir>
# Fills the Homebrew formula/cask and winget manifests from packaging templates.
# Missing assets (e.g. in a partial dry run) leave a zeroed sha256.
set -euo pipefail
version=$1 assets=$2 out=$3
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$out/homebrew" "$out/winget/Rigel.Rigel" "$out/winget/Rigel.RigelCLI"
zero=0000000000000000000000000000000000000000000000000000000000000000

sha() { # asset file name -> sha256 or zeros
  local line
  line=$(awk -v f="$1" '$2==f || $2=="*"f {print $1; exit}' "$assets/SHA256SUMS" 2>/dev/null || true)
  echo "${line:-$zero}"
}

args=(-e "s/@VERSION@/$version/g")
for t in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu; do
  up=$(echo "$t" | tr 'a-z-' 'A-Z_')
  args+=(-e "s/@SHA_CLI_${up}@/$(sha "rigel-$version-$t.tar.gz")/")
done
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  up=$(echo "$t" | tr 'a-z-' 'A-Z_')
  args+=(-e "s/@SHA_DMG_${up}@/$(sha "rigel-desktop-$version-$t.dmg")/")
done
args+=(-e "s/@SHA_MSI@/$(sha "rigel-desktop-$version-x86_64-pc-windows-msvc.msi")/")
args+=(-e "s/@SHA_CLI_ZIP@/$(sha "rigel-$version-x86_64-pc-windows-msvc.zip")/")

sed "${args[@]}" "$root/packaging/homebrew/rigel.rb.in" > "$out/homebrew/rigel.rb"
sed "${args[@]}" "$root/packaging/homebrew/rigel-desktop.rb.in" > "$out/homebrew/rigel-desktop.rb"
# Final winget file names: <Id>.yaml, <Id>.installer.yaml, <Id>.locale.en-US.yaml
for id in Rigel.Rigel:desktop Rigel.RigelCLI:cli; do
  pid=${id%%:*} pfx=${id##*:}
  sed "${args[@]}" "$root/packaging/winget/$pfx.version.yaml.in"   > "$out/winget/$pid/$pid.yaml"
  sed "${args[@]}" "$root/packaging/winget/$pfx.installer.yaml.in" > "$out/winget/$pid/$pid.installer.yaml"
  sed "${args[@]}" "$root/packaging/winget/$pfx.locale.yaml.in"    > "$out/winget/$pid/$pid.locale.en-US.yaml"
done
echo "$out"
