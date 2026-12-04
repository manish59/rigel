#!/bin/sh
# Kept so existing links keep working: the installer is scripts/install.sh, which now
# installs the prebuilt release by default (same options: --version, --cli-only, --uninstall).
#
#   curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
set -eu
here=$(cd "$(dirname "$0")" 2>/dev/null && pwd || true)
if [ -n "$here" ] && [ -f "$here/install.sh" ]; then
  exec sh "$here/install.sh" "$@"
fi
repo="${RIGEL_REPO:-manish59/rigel}"
curl -fsSL "https://raw.githubusercontent.com/$repo/main/scripts/install.sh" | sh -s -- "$@"
