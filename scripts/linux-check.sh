#!/usr/bin/env bash
# Reproduce the Linux CI job locally in Docker (clippy + tests, with gpui build deps).
# Usage: scripts/linux-check.sh [extra cargo test args]
set -euo pipefail
cd "$(dirname "$0")/.."
docker volume create rigel-cargo >/dev/null
docker volume create rigel-target >/dev/null
docker run --rm --cpus "${CPUS:-4}" \
  -v "$PWD":/work -v rigel-cargo:/usr/local/cargo/registry -v rigel-target:/target \
  -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS="${CPUS:-4}" -w /work \
  rust:1-bookworm bash -euxc '
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends cmake pkg-config libssl-dev \
      libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev \
      libx11-xcb-dev libfontconfig-dev libasound2-dev libclang-dev libdbus-1-dev perl make g++ >/dev/null
    rustup component add clippy
    cargo clippy --workspace --all-targets --keep-going -- -D warnings
    cargo test --workspace "$@"
  ' -- "$@"
