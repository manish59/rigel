#!/usr/bin/env sh
# Rebuild the checked-in example plugin fixtures (needs `rustup target add wasm32-wasip2`).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/examples/plugins"
cargo build --release --target wasm32-wasip2
for p in toy-db csv-importer toy-auth probe; do
  crate=$(echo "$p" | tr '-' '_')
  cp "target/wasm32-wasip2/release/$crate.wasm" "prebuilt/$p.wasm"
  sum=$(shasum -a 256 "prebuilt/$p.wasm" | cut -d' ' -f1)
  sed -i.bak "s/^sha256 = .*/sha256 = \"$sum\"/" "$p/rigel-plugin.toml" && rm "$p/rigel-plugin.toml.bak"
  cp "$p/rigel-plugin.toml" "prebuilt/$p.toml"
done
echo "rebuilt $(ls prebuilt/*.wasm | wc -l) fixtures"
