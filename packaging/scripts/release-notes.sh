#!/usr/bin/env bash
# Usage: release-notes.sh <version>  -> markdown on stdout.
# Uses "## [X.Y.Z]" from CHANGELOG.md, else "## [Unreleased]", else a stub.
set -euo pipefail
version=$1
root=$(cd "$(dirname "$0")/../.." && pwd)
section() {
  awk -v h="$1" '
    /^## / { if (on) exit; if (index(tolower($0), tolower(h))) { on=1; next } }
    on { print }' "$root/CHANGELOG.md"
}
notes=""
if [ -f "$root/CHANGELOG.md" ]; then
  notes=$(section "[$version]")
  [ -n "${notes//[[:space:]]/}" ] || notes=$(section "[Unreleased]")
fi
[ -n "${notes//[[:space:]]/}" ] || notes="Rigel $version."
printf '%s\n' "$notes"
cat <<NOTE

---
**Verify downloads:** \`SHA256SUMS\` lists every asset; each asset has a GitHub build-provenance attestation (\`gh attestation verify <file> --repo manish59/rigel\`).

**Signing:** ${SIGNING_NOTE:-Artifacts are unsigned. macOS apps are ad-hoc signed and not notarized (right-click > Open on first launch); Windows binaries are not Authenticode-signed (SmartScreen may warn).}
NOTE
